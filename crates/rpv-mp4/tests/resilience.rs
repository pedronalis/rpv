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
fn video(d: &Mp4Demuxer) -> u32 {
    d.streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .index
}
#[test]
fn negative_composition_offsets_in_version_0_stay_negative() {
    let original = fixture("hevc.mp4");
    let mut data = original.clone();
    let at = data.windows(4).position(|w| w == b"ctts").unwrap();
    assert_eq!(data[at + 4], 0);
    assert_eq!(
        u32::from_be_bytes(data[at + 12..at + 16].try_into().unwrap()),
        1
    );
    let offset = i32::from_be_bytes(data[at + 16..at + 20].try_into().unwrap()) as i64;
    data[at + 16..at + 20].copy_from_slice(&(-1i32).to_be_bytes());
    let first = |bytes: Vec<u8>| {
        let d = Mp4Demuxer::from_bytes(bytes).unwrap();
        let v = video(&d);
        packets(d)
            .into_iter()
            .find(|p| p.0 == v)
            .unwrap()
            .1
            .unwrap()
    };
    assert_eq!(first(data), first(original) - offset - 1);
}
#[test]
fn edit_list_with_a_playback_rate_keeps_the_track() {
    let original = fixture("h264.mp4");
    let mut data = original.clone();
    let at = data.windows(4).position(|w| w == b"elst").unwrap();
    assert_eq!(data[at + 4], 0);
    data[at + 20..at + 24].copy_from_slice(&0x0002_0000u32.to_be_bytes());
    let d = Mp4Demuxer::from_bytes(data).unwrap();
    assert_eq!(d.streams().len(), 2);
    assert_eq!(
        packets(d),
        packets(Mp4Demuxer::from_bytes(original).unwrap())
    );
}
#[test]
fn padding_shorter_than_a_box_header_inside_moov_is_ignored() {
    let original = fixture("h264.mp4");
    let mut data = original.clone();
    // QuickTime writers may end a container with a 4-byte zero terminator.
    let moov = data.windows(4).position(|w| w == b"moov").unwrap() - 4;
    let size = u32::from_be_bytes(data[moov..moov + 4].try_into().unwrap()) as usize;
    assert_eq!(moov + size, data.len());
    data.extend([0; 4]);
    data[moov..moov + 4].copy_from_slice(&(size as u32 + 4).to_be_bytes());
    assert_eq!(
        packets(Mp4Demuxer::from_bytes(data).unwrap()),
        packets(Mp4Demuxer::from_bytes(original).unwrap())
    );
}
/// The audio run loses its explicit data offset and its default-base-is-moof flag, so its data
/// starts where the video run ended: dropping the video track must not lose that position.
fn implicit_audio_offset() -> Vec<u8> {
    let mut d = fixture("h264-fragmented.mp4");
    let find = |d: &[u8], tag: &[u8], from: usize| {
        from + d[from..].windows(4).position(|w| w == tag).unwrap()
    };
    let moof = find(&d, b"moof", 0);
    let video_run = find(&d, b"trun", moof);
    let audio_header = find(&d, b"tfhd", video_run);
    let audio_run = find(&d, b"trun", audio_header);
    assert_eq!(d[audio_run + 7] & 1, 1);
    d[audio_header + 5] &= !2;
    d[audio_run + 7] &= !1;
    d.drain(audio_run + 12..audio_run + 16);
    for size_at in [moof - 4, audio_header - 12, audio_run - 4] {
        let size = u32::from_be_bytes(d[size_at..size_at + 4].try_into().unwrap()) - 4;
        d[size_at..size_at + 4].copy_from_slice(&size.to_be_bytes());
    }
    let offset = i32::from_be_bytes(d[video_run + 12..video_run + 16].try_into().unwrap()) - 4;
    d[video_run + 12..video_run + 16].copy_from_slice(&offset.to_be_bytes());
    d
}
#[test]
fn fragments_of_a_dropped_track_still_advance_the_data_offset() {
    let full = Mp4Demuxer::from_bytes(fixture("h264-fragmented.mp4")).unwrap();
    let audio = full
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Audio)
        .unwrap()
        .index;
    let original = packets(full);
    assert_eq!(
        packets(Mp4Demuxer::from_bytes(implicit_audio_offset()).unwrap()),
        original
    );
    let mut data = implicit_audio_offset();
    let at = data.windows(4).position(|w| w == b"vide").unwrap();
    data[at..at + 4].copy_from_slice(b"junk");
    let d = Mp4Demuxer::from_bytes(data).unwrap();
    assert_eq!(d.streams().len(), 1);
    assert_eq!(d.streams()[0].kind, StreamKind::Audio);
    let timed = |p: Vec<(u32, Option<i64>, Vec<u8>)>, s: Option<u32>| {
        p.into_iter()
            .filter(|p| s.is_none_or(|s| p.0 == s))
            .map(|p| (p.1, p.2))
            .collect::<Vec<_>>()
    };
    let kept = timed(packets(d), None);
    assert!(kept.len() > 90);
    assert_eq!(kept, timed(original, Some(audio)));
}
#[test]
fn seek_keeps_the_audio_interleaved_before_the_keyframe() {
    let mut d = Mp4Demuxer::from_bytes(fixture("h264-faststart.mp4")).unwrap();
    let v = video(&d);
    let base =
        |d: &Mp4Demuxer, s: u32| d.streams().iter().find(|x| x.index == s).unwrap().time_base;
    d.seek(Duration::from_secs(2), SeekMode::Keyframe).unwrap();
    let mut key = None;
    let mut audio = None;
    for _ in 0..40 {
        let p = d.read_packet().unwrap().unwrap();
        let tb = base(&d, p.stream);
        let t = p.pts.unwrap() as f64 * tb.num as f64 / tb.den as f64;
        if p.stream == v {
            key.get_or_insert((t, p.keyframe));
        } else {
            audio.get_or_insert(t);
        }
    }
    let (key, keyframe) = key.unwrap();
    let audio = audio.unwrap();
    assert!(keyframe);
    assert!(
        audio >= key - 0.05 && audio < key + 0.1,
        "audio {audio} key {key}"
    );
}
