use super::*;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn fixture(name: &str) -> Option<PathBuf> {
    let path = root().join("test-data/flv-asf").join(name);
    path.exists().then_some(path)
}

fn open(path: &Path) -> AsfDemuxer {
    AsfDemuxer::open(path).unwrap()
}

fn all_packets(path: &Path) -> Vec<Packet> {
    let mut demux = open(path);
    let mut packets = Vec::new();
    while let Some(packet) = demux.read_packet().unwrap() {
        packets.push(packet);
    }
    packets
}

#[test]
fn subpayloads_expand_into_frames_with_increasing_timestamps() {
    let Some(path) = fixture("asf-subpayloads.wmv") else {
        return;
    };
    let mut demux = open(&path);
    assert_eq!(demux.streams().len(), 1);
    assert_eq!(demux.streams()[0].kind, StreamKind::Video);
    let mut expected = vec![
        (500, vec![1, 2, 3, 4, 5]),
        (600, (0..6).collect::<Vec<u8>>()),
        (700, (0..7).collect::<Vec<u8>>()),
    ];
    for (time, data) in expected.drain(..) {
        let packet = demux.read_packet().unwrap().unwrap();
        assert_eq!(packet.dts, Some(time));
        assert_eq!(packet.pts, Some(time));
        assert_eq!(packet.data, data);
        assert!(packet.keyframe);
    }
    assert!(demux.read_packet().unwrap().is_none());
}

#[test]
fn truncated_asf_delivers_the_packets_before_the_cut() {
    let (Some(full_path), Some(cut_path)) =
        (fixture("asf-wmv2-wma2.wmv"), fixture("asf-truncated.wmv"))
    else {
        return;
    };
    let full = all_packets(&full_path);
    let cut = all_packets(&cut_path);
    assert!(!cut.is_empty(), "truncated file produced no packets");
    assert!(cut.len() <= full.len());
    // Every packet but the one the cut interrupts is byte-identical to the full file.
    let complete = cut.len().saturating_sub(1);
    for (a, b) in cut.iter().take(complete).zip(&full) {
        assert_eq!(
            (a.stream, a.pts, a.dts, a.keyframe, a.data.len()),
            (b.stream, b.pts, b.dts, b.keyframe, b.data.len())
        );
    }
    if let Some(a) = cut.last()
        && let Some(b) = full.get(complete)
    {
        assert_eq!((a.stream, a.pts, a.dts), (b.stream, b.pts, b.dts));
        assert!(a.data.len() <= b.data.len());
        assert!(b.data.starts_with(&a.data));
    }
}

fn check_seek(path: &Path, milliseconds: u64) {
    let full = all_packets(path);
    let mut demux = open(path);
    demux
        .seek(Duration::from_millis(milliseconds), SeekMode::Keyframe)
        .unwrap();
    let mut found = None;
    while let Some(packet) = demux.read_packet().unwrap() {
        if packet.keyframe && packet.dts.is_some() {
            found = Some(packet);
            break;
        }
    }
    let found = found.expect("no packet after seek");
    let target = milliseconds as i64;
    let dts = found.dts.unwrap();
    assert!(
        dts <= target,
        "{}: seek {milliseconds} landed after the target at {dts}",
        path.display()
    );
    // The resumed packet must be byte-identical to the same keyframe in a sequential read.
    let sequential = full
        .iter()
        .find(|packet| packet.dts == Some(dts) && packet.keyframe && packet.data == found.data);
    assert!(
        sequential.is_some(),
        "{}: seek {milliseconds} resumed at an unknown frame {dts}",
        path.display()
    );
}

#[test]
fn simple_index_seek_lands_on_the_previous_keyframe() {
    let Some(path) = fixture("asf-wmv2-wma2.wmv") else {
        return;
    };
    check_seek(&path, 1500);
    check_seek(&path, 2500);
    check_seek(&path, 500);
}

#[test]
fn seek_scans_when_the_simple_index_has_a_single_entry() {
    let path = root().join("target/fate/asf/bug821-2.asf");
    if !path.exists() {
        return;
    }
    check_seek(&path, 1000);
    check_seek(&path, 1500);
}

#[test]
fn seek_zero_rewinds_to_the_first_packet() {
    let Some(path) = fixture("asf-wmv2-wma2.wmv") else {
        return;
    };
    let mut demux = open(&path);
    let first = demux.read_packet().unwrap().unwrap();
    let _ = demux.read_packet().unwrap();
    demux.seek(Duration::ZERO, SeekMode::Exact).unwrap();
    let again = demux.read_packet().unwrap().unwrap();
    assert_eq!(
        (first.stream, first.pts, first.dts, first.data),
        (again.stream, again.pts, again.dts, again.data)
    );
}

#[test]
fn malformed_headers_are_errors_not_panics() {
    assert!(AsfDemuxer::from_bytes(vec![0; 4]).is_err());
    assert!(AsfDemuxer::from_bytes(vec![0; 64]).is_err());
    let mut header = GUID_HEADER.to_vec();
    header.extend_from_slice(&40u64.to_le_bytes());
    header.extend_from_slice(&0u32.to_le_bytes());
    header.extend_from_slice(&[1, 1]);
    header.extend_from_slice(&[0; 8]);
    assert!(AsfDemuxer::from_bytes(header).is_err());
}

#[test]
fn truncated_fragment_keeps_every_available_byte_like_the_bridge() {
    let mut demux =
        AsfDemuxer::from_bytes(include_bytes!("../tests/data/truncated.asf").to_vec()).unwrap();
    let mut packets = Vec::new();
    while let Some(packet) = demux.read_packet().unwrap() {
        packets.push(packet);
    }
    let last = packets.last().unwrap();
    assert_eq!(packets.len(), 53);
    assert_eq!(
        (last.stream, last.pts, last.dts),
        (0, Some(1126), Some(1126))
    );
    assert_eq!(last.data.len(), 1497);
    assert_eq!(
        rpv_bridge::md5(&last.data),
        "dab5797dbd5102c228aa901eda82123b"
    );
}

#[test]
fn riff_codec_tags_keep_their_meaning_in_lowercase() {
    for (tag, expected) in [
        (*b"xvid", Codec::Mpeg4Asp),
        (*b"davc", Codec::H264),
        (*b"wvc1", Codec::Vc1),
        (*b"dvr ", Codec::Mpeg2),
    ] {
        assert_eq!(bmp_codec(u32::from_le_bytes(tag)), expected);
    }
    assert_eq!(
        bmp_codec(u32::from_le_bytes(*b"zZzZ")),
        Codec::Other("zZzZ".into())
    );
}

#[test]
fn payload_after_an_exactly_filled_compressed_payload_is_kept() {
    // FFmpeg reads one byte past the last sub-payload and steps back over it; the regular
    // payload that follows in the same packet, and the next packet, must survive.
    let mut demux =
        AsfDemuxer::from_bytes(include_bytes!("../tests/data/compressed-payload.asf").to_vec())
            .unwrap();
    let mut packets = Vec::new();
    while let Some(packet) = demux.read_packet().unwrap() {
        packets.push((packet.pts, packet.data.len(), packet.data[0]));
    }
    assert_eq!(
        packets,
        [
            (Some(100), 40, 31),
            (Some(110), 60, 62),
            (Some(120), 50, 93)
        ]
    );
}

#[test]
fn stream_properties_embedded_in_extended_stream_properties_are_exposed() {
    // FFmpeg parses the Stream Properties object nested in an Extended Stream Properties
    // object as the next header object; stream order follows the header.
    let mut demux =
        AsfDemuxer::from_bytes(include_bytes!("../tests/data/embedded-stream.asf").to_vec())
            .unwrap();
    assert_eq!(demux.streams().len(), 2);
    let mut packets = Vec::new();
    while let Some(packet) = demux.read_packet().unwrap() {
        packets.push((packet.stream, packet.pts, packet.data.len()));
    }
    assert_eq!(packets, [(0, Some(100), 30), (1, Some(100), 20)]);
}
