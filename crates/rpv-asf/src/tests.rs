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
