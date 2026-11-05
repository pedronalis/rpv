use rpv_core::{Demuxer, SeekMode, StreamKind};
use rpv_mp4::Mp4Demuxer;
use std::{path::Path, time::Duration};
fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data")
            .join(name),
    )
    .unwrap()
}
fn packets(mut d: Mp4Demuxer) -> Vec<(u32, Option<i64>, Vec<u8>)> {
    let mut out = vec![];
    while let Some(p) = d.read_packet().unwrap() {
        out.push((p.stream, p.pts, p.data));
        assert!(out.len() < 1000);
    }
    out
}
#[test]
fn truncated_media_opens_and_delivers_every_readable_packet() {
    for name in ["h264-faststart.mp4", "h264-fragmented.mp4"] {
        let full = fixture(name);
        let data = full[..full.len() / 2].to_vec();
        let all = packets(Mp4Demuxer::from_bytes(full).unwrap());
        let expected: Vec<_> = all
            .into_iter()
            .filter(|(_, _, p)| data.windows(p.len()).any(|w| w == p))
            .collect();
        assert!(expected.len() > 10 && expected.len() < 143, "{name}");
        let actual =
            packets(Mp4Demuxer::from_bytes(data).expect("truncated media must still open"));
        assert_eq!(actual, expected, "{name}");
        println!("{name}: {} readable packets before cut", actual.len());
    }
}
#[test]
fn unsupported_track_is_skipped_without_losing_the_other_track() {
    for (from, to, survivor) in [
        (b"soun", b"junk", StreamKind::Video),
        (b"mp4a", b"enca", StreamKind::Video),
        (b"avc1", b"zzzz", StreamKind::Audio),
    ] {
        let mut data = fixture("h264.mp4");
        let at = data.windows(4).rposition(|w| w == from).unwrap();
        data[at..at + 4].copy_from_slice(to);
        let d = Mp4Demuxer::from_bytes(data).unwrap();
        assert_eq!(d.streams().len(), 1);
        assert_eq!(d.streams()[0].kind, survivor);
        assert!(!packets(d).is_empty());
    }
}
#[test]
fn unreadable_middle_chunk_is_skipped_and_later_samples_survive() {
    let mut data = fixture("h264.mp4");
    let at = data.windows(4).position(|w| w == b"stco").unwrap();
    let count = u32::from_be_bytes(data[at + 8..at + 12].try_into().unwrap()) as usize;
    assert!(count > 2);
    let entry = at + 12 + 4 * (count / 2);
    data[entry..entry + 4].copy_from_slice(&u32::MAX.to_be_bytes());
    let full = packets(Mp4Demuxer::from_bytes(fixture("h264.mp4")).unwrap());
    let recovered = packets(Mp4Demuxer::from_bytes(data).unwrap());
    assert!(recovered.len() < full.len());
    assert!(recovered.len() > 100);
    assert!(recovered.iter().any(|p| Some(p) == full.last()));
}
#[test]
fn open_stops_at_moov_and_does_not_parse_later_fragments() {
    let mut data = fixture("h264-fragmented.mp4");
    let at = data.windows(4).position(|w| w == b"tfhd").unwrap();
    data[at + 8..at + 12].copy_from_slice(&u32::MAX.to_be_bytes());
    let d = Mp4Demuxer::from_bytes(data).expect("opening only needs moov");
    assert_eq!(d.streams().len(), 2);
}
#[test]
fn seek_starts_on_a_video_sync_sample() {
    let mut d = Mp4Demuxer::from_bytes(fixture("hevc.mp4")).unwrap();
    d.seek(Duration::from_secs(1), SeekMode::Keyframe).unwrap();
    let p = d.read_packet().unwrap().unwrap();
    assert!(p.keyframe);
    assert_eq!(
        d.streams()
            .iter()
            .find(|s| s.index == p.stream)
            .unwrap()
            .kind,
        StreamKind::Video
    );
    assert!(p.pts.unwrap() <= 16000);
}
#[test]
fn corrupt_nal_length_is_skipped_before_it_reaches_the_decoder() {
    let original = fixture("h264-faststart.mp4");
    let full = packets(Mp4Demuxer::from_bytes(original.clone()).unwrap());
    let bad = full.iter().filter(|p| p.0 == 0).nth(20).unwrap();
    let mut bytes = original;
    let at = bytes.windows(bad.2.len()).position(|w| w == bad.2).unwrap();
    bytes[at..at + 4].copy_from_slice(&u32::MAX.to_be_bytes());
    let recovered = packets(Mp4Demuxer::from_bytes(bytes).unwrap());
    assert_eq!(recovered.len(), full.len() - 1);
    assert!(recovered.iter().any(|p| Some(p) == full.last()));
}
