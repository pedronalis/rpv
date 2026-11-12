//! Malformed input: truncated and corrupt frames are `Error::Invalid` and keep the frames
//! decoded before them; unsupported layouts are `Error::Unsupported`. Lost and bad-quality
//! frames themselves are compared with FFmpeg in `oracle.rs` (`*-lossy*`).

mod common;
use common::*;
use rpv_amr::{AmrDemuxer, Band, Decoder};
use rpv_core::{AudioDecoder, Codec, Demuxer, Error, Packet, Rational, StreamInfo};

fn info(codec: &str, channels: u16, sample_rate: u32) -> StreamInfo {
    StreamInfo {
        index: 0,
        kind: rpv_core::StreamKind::Audio,
        codec: Codec::Other(codec.into()),
        time_base: Rational {
            num: 1,
            den: i64::from(sample_rate.max(1)),
        },
        language: None,
        title: None,
        default: true,
        forced: false,
        extradata: Vec::new(),
        width: 0,
        height: 0,
        sample_rate,
        channels,
    }
}

#[test]
fn unsupported_layouts_and_other_codecs_are_reported() {
    for (codec, channels, rate) in [("amr_nb", 2, 8000), ("amr_wb", 1, 8000), ("aac", 1, 8000)] {
        assert!(matches!(
            Decoder::new(&info(codec, channels, rate)),
            Err(Error::Unsupported(_))
        ));
    }
    assert!(Decoder::new(&info("amr_nb", 1, 8000)).is_ok());
    assert!(Decoder::new(&info("amr_wb", 1, 16000)).is_ok());
}

#[test]
fn truncated_and_empty_frames_are_invalid_and_keep_earlier_frames() {
    for name in ["nb-switch.amr", "wb-switch.awb"] {
        let stream = read(&data(name));
        let mut decoder = Decoder::new(&stream.info).unwrap();
        let band = decoder.band();
        assert!(matches!(
            decoder.decode_packet(&[]).error,
            Some(Error::Invalid(_))
        ));
        for packet in &stream.packets[..20] {
            for cut in 1..packet.len() {
                let decoded = decoder.decode_packet(&packet[..cut]);
                assert!(decoded.samples.is_empty(), "{name}");
                assert!(matches!(decoded.error, Some(Error::Invalid(_))), "{name}");
            }
            // A whole frame followed by a truncated one keeps the first frame.
            let mut joined = packet.clone();
            joined.extend(&packet[..packet.len() / 2]);
            let decoded = decoder.decode_packet(&joined);
            assert_eq!(decoded.samples.len(), band.frame_len(), "{name}");
            assert!(matches!(decoded.error, Some(Error::Invalid(_))), "{name}");
        }
    }
}

#[test]
fn reserved_frame_types_are_invalid() {
    let nb = Decoder::new(&info("amr_nb", 1, 8000)).unwrap();
    let wb = Decoder::new(&info("amr_wb", 1, 16000)).unwrap();
    for (mut decoder, reserved) in [(nb, 9..15), (wb, 10..14)] {
        for kind in reserved {
            let decoded = decoder.decode_packet(&[(kind << 3) | 4; 64]);
            assert!(decoded.samples.is_empty());
            assert!(
                matches!(decoded.error, Some(Error::Invalid(_))),
                "type {kind}"
            );
        }
    }
}

#[test]
fn errors_keep_queued_samples_and_timestamps() {
    let stream = read(&data("nb-switch.amr"));
    let mut decoder = Decoder::new(&stream.info).unwrap();
    let mut data = stream.packets[0].clone();
    data.extend(&stream.packets[1]);
    data.push(15 << 3 | 4); // NO_DATA: an error in FFmpeg's decoder too
    let packet = Packet {
        stream: 0,
        pts: Some(160),
        dts: None,
        duration: None,
        keyframe: true,
        data,
    };
    assert!(matches!(decoder.send(&packet), Err(Error::Invalid(_))));
    let frame = decoder.receive().unwrap().unwrap();
    assert_eq!(
        (frame.pts, frame.samples.len(), frame.channels),
        (160, 320, 1)
    );
    assert!(decoder.receive().unwrap().is_none());
}

#[test]
fn storage_demuxer_rejects_foreign_and_multichannel_files_and_keeps_a_truncated_tail() {
    assert!(matches!(
        AmrDemuxer::from_bytes(b"RIFF....".to_vec()),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        AmrDemuxer::from_bytes(b"#!AMR_MC1.0\n\0\0\0\x01".to_vec()),
        Err(Error::Unsupported(_))
    ));
    let empty = AmrDemuxer::from_bytes(b"#!AMR-WB\n".to_vec()).unwrap();
    assert_eq!(empty.streams()[0].codec, Codec::Other("amr_wb".into()));
    let mut bytes = std::fs::read(data("nb-12k2.amr")).unwrap();
    bytes.truncate(bytes.len() - 10);
    let mut demux = AmrDemuxer::from_bytes(bytes).unwrap();
    let info = demux.streams()[0].clone();
    assert_eq!(Band::of(&info.codec), Some(Band::Narrow));
    let mut decoder = Decoder::new(&info).unwrap();
    let mut last = None;
    let mut count = 0;
    while let Some(packet) = demux.read_packet().unwrap() {
        last = Some(decoder.decode_packet(&packet.data));
        count += 1;
    }
    assert_eq!(count, 100);
    assert!(matches!(last.unwrap().error, Some(Error::Invalid(_))));
    demux
        .seek(
            std::time::Duration::from_secs(1),
            rpv_core::SeekMode::Keyframe,
        )
        .unwrap();
    assert_eq!(demux.read_packet().unwrap().unwrap().pts, Some(8000));
}
