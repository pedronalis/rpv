mod support;

use std::path::Path;

use rpv_core::{Packet, PixelFormat, VideoDecoder};

fn fixture(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

#[test]
fn decodes_generated_dnxhr() {
    // The hashes are the FFmpeg framemd5 values for each fixture; pinning them
    // makes the normal test suite notice a decoder regression without needing
    // the external FATE corpus or the FFmpeg binary.
    let cases: &[(&str, PixelFormat, u32, u32, &[&str])] = &[
        (
            "dnxhr-lb.mov",
            PixelFormat::Yuv422p,
            320,
            240,
            &[
                "32d505d747b1c192db929d3d920c1136",
                "e8702e1d5a6eaa8963e37531b30969cb",
            ],
        ),
        (
            "dnxhr-hqx.mov",
            PixelFormat::Yuv422p10,
            320,
            240,
            &[
                "6b9e5d33a9f6d0850237f8870002309d",
                "089ec31a55e12da066f43139d892fabe",
            ],
        ),
        (
            "dnxhr-sq.mov",
            PixelFormat::Yuv422p,
            320,
            240,
            &[
                "4a9e7dc558bb5e5820ba9026eba256c3",
                "17ab237c31825c548a82fb8a87fba310",
            ],
        ),
        (
            "dnxhr-hq.mov",
            PixelFormat::Yuv422p,
            320,
            240,
            &[
                "0136ee0034939576550a5edfb3c200d2",
                "aeae8b8e8b3b79a320519259ffab58dd",
            ],
        ),
        (
            "dnxhr-444.mov",
            PixelFormat::Yuv444p10,
            320,
            240,
            &[
                "e262e3e7c39c2bb99f9615e828c839cc",
                "e6dd90eb0600dbfec05647794be67a4f",
            ],
        ),
        (
            "dnxhr-444-gbr.mov",
            PixelFormat::Gbrp10,
            320,
            240,
            &[
                "cc0d9459d5bad61cd6ca66fba57878d2",
                "4b3c0657795fd64024088748fc3d3493",
            ],
        ),
    ];
    for &(name, format, width, height, hashes) in cases {
        let (frames, error) = support::decode(&fixture(name));
        assert!(error.is_none(), "{name}: {error:?}");
        assert_eq!(frames.len(), hashes.len(), "{name}");
        for (index, frame) in frames.iter().enumerate() {
            assert_eq!(frame.width, width, "{name}");
            assert_eq!(frame.height, height, "{name}");
            assert!(std::mem::discriminant(&frame.format) == std::mem::discriminant(&format));
            assert_eq!(frame.planes.len(), 3);
            assert_eq!(
                support::md5(&support::frame_bytes(frame)),
                hashes[index],
                "{name} frame {index}"
            );
            for plane in &frame.planes {
                assert_eq!(plane.data.len(), plane.stride * height as usize);
            }
        }
    }
}

fn packet(data: Vec<u8>) -> Packet {
    Packet {
        stream: 0,
        pts: Some(0),
        dts: Some(0),
        duration: None,
        keyframe: true,
        data,
    }
}

#[test]
fn rejects_truncated_and_impossible_headers() {
    let mut decoder = rpv_dnxhd::Decoder::new();
    assert!(decoder.send(&packet(vec![0; 8])).is_err());

    let valid = support::decode_packets(&fixture("dnxhr-lb.mov"))[0]
        .data
        .clone();
    assert!(decoder.send(&packet(valid[..100].to_vec())).is_err());

    let mut oversized = valid.clone();
    oversized[0x18..0x1a].copy_from_slice(&u16::MAX.to_be_bytes());
    oversized[0x1a..0x1c].copy_from_slice(&u16::MAX.to_be_bytes());
    assert!(decoder.send(&packet(oversized)).is_err());

    let mut unknown = valid;
    unknown[0x28..0x2c].copy_from_slice(&9999u32.to_be_bytes());
    assert!(decoder.send(&packet(unknown)).is_err());
}

#[test]
fn raw_frame_size_matches_the_elementary_stream_layout() {
    assert_eq!(rpv_dnxhd::raw_frame_size(1274, 3840, 2160), Some(749568));
    assert_eq!(rpv_dnxhd::raw_frame_size(1274, 256, 1536), Some(36864));
    assert_eq!(rpv_dnxhd::raw_frame_size(1260, 1920, 1080), Some(835584));
    assert_eq!(rpv_dnxhd::raw_frame_size(9999, 1920, 1080), None);
}

#[test]
fn zero_macroblock_rows_are_rejected_without_panic() {
    let mut pkt = support::decode_packets(&fixture("dnxhr-lb.mov")).remove(0);
    pkt.data[0x16c..0x16e].fill(0);
    assert!(rpv_dnxhd::Decoder::new().send(&pkt).is_err());
}

#[test]
fn flush_discards_output_and_accepts_a_new_packet() {
    let pkt = support::decode_packets(&fixture("dnxhr-lb.mov")).remove(0);
    let mut decoder = rpv_dnxhd::Decoder::new();
    decoder.send(&pkt).unwrap();
    decoder.flush();
    assert!(decoder.receive().unwrap().is_none());
    decoder.send(&pkt).unwrap();
    assert!(decoder.receive().unwrap().is_some());
}

#[test]
fn unconsumed_output_is_bounded_and_recovers_after_flush() {
    let pkt = support::decode_packets(&fixture("dnxhr-lb.mov")).remove(0);
    let mut decoder = rpv_dnxhd::Decoder::new();
    for _ in 0..4 {
        decoder.send(&pkt).unwrap();
    }
    assert!(decoder.send(&pkt).is_err());
    decoder.flush();
    decoder.send(&pkt).unwrap();
    assert!(decoder.receive().unwrap().is_some());
}
