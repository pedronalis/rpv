use rpv_bridge::{BridgeDemuxer, md5};
use rpv_core::{Demuxer, SeekMode};
use rpv_mp4::Mp4Demuxer;
use std::{path::Path, time::Duration};
#[test]
fn regular_and_fragmented_packets_match_bridge() {
    let names: Vec<String> = ["h264", "hevc", "av1"]
        .iter()
        .flat_map(|c| [format!("{c}.mp4"), format!("{c}-fragmented.mp4")])
        .chain(
            [
                "h264-multifragment.mp4",
                "h264-explicit-base.mp4",
                "h264-offset.mp4",
                "h264-wide.mp4",
                "mp4-ac3.mp4",
                "mp4-eac3.mp4",
                "mp4-libopus.mp4",
                "mp4-flac.mp4",
                "mp4-vp9.mp4",
                "mp4-mpeg4.mp4",
                "mp4-mp3.mp4",
            ]
            .into_iter()
            .map(String::from),
        )
        .collect();
    for name in names {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data")
            .join(&name);
        let mut own = Mp4Demuxer::open(&path).unwrap();
        let mut oracle = BridgeDemuxer::open(&path).unwrap();
        assert_eq!(own.streams().len(), oracle.streams().len(), "{name}");
        for (a, b) in own.streams().iter().zip(oracle.streams()) {
            assert_eq!(
                (
                    &a.codec,
                    a.kind,
                    a.time_base,
                    a.width,
                    a.height,
                    a.sample_rate,
                    a.channels,
                    &a.extradata,
                    &a.language,
                    a.default,
                    a.forced
                ),
                (
                    &b.codec,
                    b.kind,
                    b.time_base,
                    b.width,
                    b.height,
                    b.sample_rate,
                    b.channels,
                    &b.extradata,
                    &b.language,
                    b.default,
                    b.forced
                ),
                "{name} stream {}",
                a.index
            );
        }
        let mut n = 0;
        loop {
            match (own.read_packet().unwrap(), oracle.read_packet().unwrap()) {
                (None, None) => break,
                (Some(a), Some(b)) => assert_eq!(
                    (
                        a.stream,
                        a.pts,
                        a.dts,
                        a.duration,
                        a.keyframe,
                        a.data.len(),
                        md5(&a.data)
                    ),
                    (
                        b.stream,
                        b.pts,
                        b.dts,
                        b.duration,
                        b.keyframe,
                        b.data.len(),
                        md5(&b.data)
                    ),
                    "{name} packet {n}"
                ),
                _ => panic!("{name} count {n}"),
            }
            n += 1;
        }
        own.seek(Duration::from_secs(1), SeekMode::Exact).unwrap();
        assert!(own.read_packet().unwrap().is_some());
        println!("{name}: {n} identical packets");
    }
}
