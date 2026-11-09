mod common;
use rpv_core::{Packet, VideoDecoder};
use rpv_vp8::Decoder;

fn packets() -> Vec<Packet> {
    common::ivf_frames(include_bytes!("data/tiny.ivf"))
        .into_iter()
        .map(|(data, ts)| Packet {
            stream: 0,
            pts: Some(7 + ts * 200),
            dts: None,
            duration: Some(200),
            keyframe: data[0] & 1 == 0,
            data,
        })
        .collect()
}

#[test]
fn generated_odd_sized_sequence_matches_ffmpeg_yuv_and_pts() {
    let mut decoder = Decoder::new();
    let expected = [
        "6c684ebc4d51c479c32cd2750ac870cf",
        "0ae325e769de210c10f801b6524c1c24",
        "a4181bbb846a814ccf758db94ef01852",
        "248e13c139e76d315972da18189da40c",
    ];
    let packets = packets();
    assert_eq!(packets.len(), 4);
    let mut hashes = Vec::new();
    for (i, packet) in packets.iter().enumerate() {
        decoder.send(packet).unwrap();
        let frame = VideoDecoder::receive(&mut decoder).unwrap().unwrap();
        assert_eq!((frame.width, frame.height), (65, 49));
        assert!(matches!(frame.format, rpv_core::PixelFormat::Yuv420p));
        assert_eq!(frame.pts, 7 + i as i64 * 200);
        let yuv = common::pack(&frame);
        assert_eq!(yuv.len(), 4835);
        hashes.push(common::hex(&common::md5(&yuv)));
        assert!(VideoDecoder::receive(&mut decoder).unwrap().is_none());
    }
    assert_eq!(hashes, expected);
}

#[test]
fn flush_discards_queued_output_and_requires_a_new_keyframe() {
    let packets = packets();
    let mut decoder = Decoder::new();
    decoder.send(&packets[0]).unwrap();
    VideoDecoder::flush(&mut decoder);
    VideoDecoder::flush(&mut decoder);
    assert!(
        VideoDecoder::receive(&mut decoder).unwrap().is_none(),
        "pre-seek frame survived flush"
    );
    assert!(!packets[1].keyframe);
    assert!(
        decoder.send(&packets[1]).is_err(),
        "stale reference survived flush"
    );
    assert!(VideoDecoder::receive(&mut decoder).unwrap().is_none());
    decoder.send(&packets[0]).unwrap();
    let frame = VideoDecoder::receive(&mut decoder).unwrap().unwrap();
    assert_eq!(
        common::hex(&common::md5(&common::pack(&frame))),
        "6c684ebc4d51c479c32cd2750ac870cf"
    );
}

#[test]
fn external_corpus_cannot_be_accepted_when_missing_or_empty() {
    let folder = std::env::temp_dir().join(format!("rpv-vp8-empty-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    for path in [&folder, &folder.join("absent")] {
        assert!(std::panic::catch_unwind(|| common::vectors_from(path)).is_err());
    }
    std::fs::remove_dir(&folder).unwrap();
}

#[test]
fn external_corpus_rejects_replaced_vectors_even_with_seventeen_files() {
    let folder = std::env::temp_dir().join(format!("rpv-vp8-replaced-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    for i in 1..=17 {
        std::fs::write(
            folder.join(format!("vp80-00-comprehensive-{i:03}.ivf")),
            include_bytes!("data/tiny.ivf"),
        )
        .unwrap();
    }
    let rejected = std::panic::catch_unwind(|| common::vectors_from(&folder)).is_err();
    std::fs::remove_dir_all(&folder).unwrap();
    assert!(
        rejected,
        "seventeen substituted vectors were accepted as FATE"
    );
}

#[test]
fn frame_metadata_does_not_confuse_clamping_with_full_range() {
    let mut decoder = Decoder::new();
    decoder.send(&packets()[0]).unwrap();
    let mut frame = VideoDecoder::receive(&mut decoder).unwrap().unwrap();
    let mut container = rpv_core::video_metadata::FrameMetadata::unspecified(8);
    container.color.origin = rpv_core::video_metadata::Origin::Container;
    container.color.value.matrix = 9;
    container.presence.matrix = true;
    container.color.value.range = rpv_core::video_metadata::Range::Full;
    container.presence.range = true;
    frame.set_container_metadata(Some(container));
    let raw = frame.metadata();
    assert_eq!(
        raw.decoded.color.value.matrix,
        u16::from(frame.color.matrix)
    );
    assert!(raw.decoded.presence.matrix);
    assert!(!raw.decoded.presence.range);
    assert!(!raw.decoded.presence.primaries);
    assert!(!raw.decoded.presence.transfer);
    assert_eq!(raw.resolve(8).metadata.color.value.matrix, 5);
    assert_eq!(
        raw.resolve(8).metadata.color.value.range,
        rpv_core::video_metadata::Range::Full
    );
}
