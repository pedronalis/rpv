//! Corrupt, truncated and mutated packets and files must produce errors, never panics.

mod common;
use common::*;
use rpv_ape::{ApeDemuxer, Decoder, Header};
use rpv_core::{Codec, Demuxer, Error, SeekMode};
use std::time::Duration;

fn invalid(result: rpv_core::Result<Vec<i32>>, context: &str) {
    match result {
        Err(Error::Invalid(_)) => (),
        other => panic!(
            "{context}: expected Invalid, got {:?}",
            other.map(|s| s.len())
        ),
    }
}

#[test]
fn damaged_packets_are_invalid() {
    for (name, _, _) in fixtures() {
        let ape = load(&name);
        let packet = &ape.packets[0];
        let mut decoder = ape.decoder();
        invalid(decoder.decode_packet(&[]), &name);
        invalid(decoder.decode_packet(&packet[..8]), &name);
        for blocks in [0u32, rpv_ape::MAX_FRAME_BLOCKS + 1, u32::MAX] {
            let mut bad = packet.clone();
            bad[..4].copy_from_slice(&blocks.to_le_bytes());
            invalid(decoder.decode_packet(&bad), &name);
        }
        let mut offset = packet.clone();
        offset[4..8].copy_from_slice(&4u32.to_le_bytes());
        invalid(decoder.decode_packet(&offset), &name);
        if name.starts_with("silence") {
            continue;
        }
        // Every truncation loses residuals; flipped bits change samples, which the CRC catches.
        for cut in (9..packet.len()).step_by(packet.len() / 16 + 1) {
            invalid(
                ape.decoder().decode_packet(&packet[..cut]),
                &format!("{name} cut at {cut}"),
            );
        }
        for at in [16, packet.len() / 2, packet.len() * 3 / 4] {
            let mut flipped = packet.clone();
            flipped[at] ^= 0x10;
            invalid(
                ape.decoder().decode_packet(&flipped),
                &format!("{name} flip at {at}"),
            );
        }
        // Lenient decoding still reports the truncation, after the steps it completed.
        let (samples, result) = ape
            .decoder()
            .decode_packet_lenient(&packet[..packet.len() / 2]);
        assert!(matches!(result, Err(Error::Invalid(_))), "{name}");
        assert_eq!(
            samples.len() % (4608 * ape.decoder().channels()),
            0,
            "{name}"
        );
    }
}

#[test]
fn unsupported_streams_are_refused() {
    let ape = load("stereo16-c2000");
    let header = Header::parse(&ape.info.extradata).unwrap();
    assert_eq!((header.version, header.compression), (3990, 2000));
    let refused = |info: &rpv_core::StreamInfo, bits| Decoder::new(info, bits).err();
    for bits in [0, 12, 32] {
        assert!(matches!(
            refused(&ape.info, bits),
            Some(Error::Unsupported(_))
        ));
    }
    let mut info = ape.info.clone();
    info.channels = 3;
    assert!(matches!(refused(&info, 16), Some(Error::Unsupported(_))));
    let mut info = ape.info.clone();
    info.extradata = Header {
        version: 3980,
        ..header
    }
    .to_extradata();
    assert!(matches!(refused(&info, 16), Some(Error::Unsupported(_))));
    let mut info = ape.info.clone();
    info.codec = Codec::Other("tta".into());
    assert!(matches!(refused(&info, 16), Some(Error::Unsupported(_))));
    for compression in [0, 1500, 6000] {
        let mut info = ape.info.clone();
        info.extradata = Header {
            compression,
            ..header
        }
        .to_extradata();
        assert!(matches!(refused(&info, 16), Some(Error::Invalid(_))));
    }
    let mut info = ape.info.clone();
    info.extradata.pop();
    assert!(matches!(refused(&info, 16), Some(Error::Invalid(_))));
    let mut info = ape.info.clone();
    info.time_base.den = 0;
    assert!(matches!(refused(&info, 16), Some(Error::Invalid(_))));
}

#[test]
fn the_demuxer_reports_the_stream_and_seeks() {
    let bytes = std::fs::read(data("long16-c2000.ape")).unwrap();
    let mut demux = ApeDemuxer::from_bytes(bytes.clone()).unwrap();
    let info = demux.streams()[0].clone();
    assert_eq!(info.codec, Codec::Other("ape".into()));
    assert_eq!((info.sample_rate, info.channels), (8000, 2));
    assert_eq!(info.extradata.len(), 6);
    assert_eq!(demux.bits_per_sample(), 16);
    assert_eq!(demux.audio_coding(0).bits_per_sample, 16);
    assert_eq!(demux.duration(), Some(Duration::from_secs(10)));
    let mut pts = Vec::new();
    while let Some(packet) = demux.read_packet().unwrap() {
        assert_eq!(packet.pts, Some(pts.len() as i64 * 73728));
        pts.push(packet.pts.unwrap());
    }
    assert_eq!(pts.len(), 2);
    demux
        .seek(Duration::from_millis(9500), SeekMode::Keyframe)
        .unwrap();
    assert_eq!(demux.read_packet().unwrap().unwrap().pts, Some(73728));
    demux.seek(Duration::ZERO, SeekMode::Exact).unwrap();
    assert_eq!(demux.read_packet().unwrap().unwrap().pts, Some(0));

    // A truncated file ends with the frame it cuts; the frames before it still decode.
    let ape = load_bytes(bytes[..bytes.len() - 4000].to_vec());
    assert_eq!(ape.packets.len(), 2);
    let mut decoder = ape.decoder();
    decoder.decode_packet(&ape.packets[0]).unwrap();
    assert!(decoder.decode_packet(&ape.packets[1]).is_err());
    let ape = load_bytes(bytes[..bytes.len() / 3].to_vec());
    assert_eq!(ape.packets.len(), 1);

    // Unknown versions, garbage and a seek table past the end of the file.
    let mut newer = bytes.clone();
    newer[4..6].copy_from_slice(&4000u16.to_le_bytes());
    assert!(matches!(
        ApeDemuxer::from_bytes(newer),
        Err(Error::Unsupported(_))
    ));
    assert!(matches!(
        ApeDemuxer::from_bytes(b"RIFF....WAVEfmt ".repeat(8)),
        Err(Error::Invalid(_))
    ));
    assert!(ApeDemuxer::from_bytes(Vec::new()).is_err());
    assert!(ApeDemuxer::from_bytes(bytes[..80].to_vec()).is_err());
}
