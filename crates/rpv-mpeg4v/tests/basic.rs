mod support;
use rpv_core::{Packet, VideoDecoder};

fn packet(data: Vec<u8>) -> Packet {
    Packet {
        stream: 0,
        pts: Some(0),
        dts: None,
        duration: None,
        keyframe: true,
        data,
    }
}
fn data() -> Vec<u8> {
    include_bytes!("data/tiny.m4v").to_vec()
}

#[test]
fn flush_discards_pending_frames_and_restarts() {
    let mut decoder = rpv_mpeg4v::Decoder::new();
    decoder.send(&packet(data())).unwrap();
    decoder.flush();
    assert!(decoder.receive().unwrap().is_none());
    decoder.send(&packet(data())).unwrap();
    assert!(decoder.receive().unwrap().is_some());
}

#[test]
fn failed_packet_cannot_publish_partial_output() {
    let mut bytes = data();
    bytes.extend_from_slice(&[0, 0, 1, 0xb6, 0x10, 0x60, 0x00]);
    let mut decoder = rpv_mpeg4v::Decoder::new();
    assert!(decoder.send(&packet(bytes)).is_err());
    decoder.drain().unwrap();
    assert!(decoder.receive().unwrap().is_none());
    decoder.send(&packet(data())).unwrap();
    assert!(decoder.receive().unwrap().is_some());
}

#[test]
fn input_and_unconsumed_output_are_bounded() {
    let mut decoder = rpv_mpeg4v::Decoder::new();
    assert!(decoder.send(&packet(vec![0; (64 << 20) + 1])).is_err());
    assert!(decoder.send(&packet(data().repeat(20))).is_err());
    assert!(decoder.receive().unwrap().is_none());
}

#[test]
fn generated_mpeg4_matches_pinned_oracle() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/tiny.m4v");
    let (frames, error) = support::decode(&path);
    assert!(error.is_none(), "{error:?}");
    let expected = [
        "8cd4f6738088d7bbfc6e6290321363fd",
        "8cd4f6738088d7bbfc6e6290321363fd",
        "8cd4f6738088d7bbfc6e6290321363fd",
        "f7e8788194a6d1b077970c05bf807209",
        "f7a24786b15130cc3a66307290670551",
    ];
    let actual: Vec<_> = frames
        .iter()
        .map(|f| support::md5(&support::frame_bytes(f)))
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn bounded_avi_oracle_returns_exactly_the_requested_prefix() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/tiny.avi");
    let (frames, error) = support::decode_avi_limit(&path, 3);
    assert!(error.is_none(), "{error:?}");
    assert_eq!(frames.len(), 3);
}

#[test]
fn failed_packet_preserves_previously_queued_frames() {
    let mut decoder = rpv_mpeg4v::Decoder::new();
    decoder.send(&packet(data())).unwrap();
    let mut bad = data();
    bad.extend_from_slice(&[0, 0, 1, 0xb6, 0x10, 0x60, 0]);
    assert!(decoder.send(&packet(bad)).is_err());
    decoder.drain().unwrap();
    let mut count = 0;
    while decoder.receive().unwrap().is_some() {
        count += 1;
    }
    assert_eq!(count, 5);
}

#[test]
fn h263_pending_frames_obey_the_same_queue_limit_as_mpeg4() {
    let data = include_bytes!("data/h263-intra.bin").to_vec();
    let mut decoder = rpv_mpeg4v::Decoder::new();
    for pts in 0..64 {
        let packet = Packet {
            stream: 0,
            pts: Some(pts),
            dts: None,
            duration: None,
            keyframe: true,
            data: data.clone(),
        };
        decoder.send(&packet).unwrap();
    }
    assert!(
        decoder
            .send(&Packet {
                stream: 0,
                pts: Some(64),
                dts: None,
                duration: None,
                keyframe: true,
                data
            })
            .is_err()
    );
    decoder.drain().unwrap();
    let mut frames = 0;
    while decoder.receive().unwrap().is_some() {
        frames += 1;
    }
    assert_eq!(frames, 64);
}

#[test]
fn avi_pictures_without_pts_take_the_dts_like_ffmpeg() {
    // AVI stamps only B pictures; FFmpeg's best-effort stamps of tiny.avi are
    // 25, 50, 75, 100 and none for the drained I, which follows on here.
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/tiny.avi");
    let (frames, error) = support::decode_avi_limit(&path, 5);
    assert!(error.is_none(), "{error:?}");
    let pts: Vec<i64> = frames.iter().map(|f| f.pts).collect();
    assert_eq!(pts, [25, 50, 75, 100, 125]);
}

#[test]
fn spark_escape_widths_reconstruct_the_same_picture_after_flush() {
    // One 16x16 intra macroblock with a single AC coefficient of -12.
    let mut decoder = rpv_mpeg4v::Decoder::spark();
    let mut reference = None;
    for (version, escape) in [
        (0, "1000000 11110100"),
        (1, "0 1000000 1110100"),
        (1, "1 1000000 11111110100"),
    ] {
        let bits = format!(
            "00000000000000001 {version:05b} 00000000 000 00010000 00010000 00 0 00101 0 \
             1 00010 01111111 0000011 {escape} 01111111 01111111 01111111 11111111 11111111"
        );
        let mut data = vec![];
        for (i, b) in bits.bytes().filter(|&b| b != b' ').enumerate() {
            if i % 8 == 0 {
                data.push(0);
            }
            data[i / 8] |= (b - b'0') << (7 - i % 8);
        }
        decoder.flush();
        assert!(
            decoder
                .send(&packet(data[..data.len() - 1].to_vec()))
                .is_err()
        );
        decoder.send(&packet(data)).unwrap();
        decoder.drain().unwrap();
        let frame = decoder.receive().unwrap().unwrap();
        assert_eq!((frame.width, frame.height), (16, 16));
        let y = &frame.planes[0].data;
        assert_ne!(y[0], y[7]);
        assert_eq!(reference.get_or_insert_with(|| y.clone()), y);
    }
}
