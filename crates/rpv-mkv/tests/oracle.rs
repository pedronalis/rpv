use rpv_bridge::{BridgeDemuxer, md5};
use rpv_core::Demuxer;
use rpv_mkv::MkvDemuxer;
use std::path::Path;
#[test]
fn packets_match_bridge() {
    let mut names: Vec<String> = [
        "h264.mkv",
        "hevc.mkv",
        "av1.mkv",
        "aac.mka",
        "ac3.mka",
        "eac3.mka",
        "libopus.mka",
        "flac.mka",
        // scripts/generate-mkv-edge.sh: VfW video, 24-bit and big-endian PCM, zlib subtitles.
        "vfw-xvid.mkv",
        "pcm24.mka",
        "pcm16be.mka",
        "zlib-subs.mkv",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    for video in ["h264", "hevc", "av1"] {
        for audio in ["aac", "ac3", "eac3", "libopus", "flac"] {
            names.push(format!("matrix-{video}-{audio}.mkv"));
        }
    }
    for name in names {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data")
            .join(&name);
        let mut own = MkvDemuxer::open(&path).unwrap();
        let mut bridge = BridgeDemuxer::open(&path).unwrap();
        assert_eq!(
            own.streams().len(),
            bridge.streams().len(),
            "{name} streams"
        );
        for (a, b) in own.streams().iter().zip(bridge.streams()) {
            assert_eq!(
                (
                    a.index,
                    a.kind,
                    a.time_base,
                    &a.language,
                    &a.title,
                    a.default,
                    a.forced
                ),
                (
                    b.index,
                    b.kind,
                    b.time_base,
                    &b.language,
                    &b.title,
                    b.default,
                    b.forced
                ),
                "{name} track metadata"
            );
            // FFmpeg lifts in-band headers (the MPEG-4 VOL of VfW video) into extradata while probing;
            // the container stores none, and the decoder reads them from the first packet anyway.
            let first = |index: u32| {
                let mut d = MkvDemuxer::open(&path).unwrap();
                std::iter::from_fn(|| d.read_packet().unwrap())
                    .find(|p| p.stream == index)
                    .map(|p| p.data)
            };
            let lifted = a.extradata.is_empty()
                && !b.extradata.is_empty()
                && first(a.index).is_some_and(|d| d.starts_with(&b.extradata));
            let b_extradata = if lifted { &a.extradata } else { &b.extradata };
            assert_eq!(
                (
                    &a.codec,
                    a.width,
                    a.height,
                    a.sample_rate,
                    a.channels,
                    &a.extradata
                ),
                (
                    &b.codec,
                    b.width,
                    b.height,
                    b.sample_rate,
                    b.channels,
                    b_extradata
                ),
                "{name} stream {}",
                a.index
            );
        }
        assert_eq!(own.attachments().len(), bridge.attachments().len());
        for (a, b) in own.attachments().iter().zip(bridge.attachments()) {
            assert_eq!(
                (&a.name, &a.mime, md5(&a.data)),
                (&b.name, &b.mime, md5(&b.data))
            );
        }
        let mut count = 0;
        loop {
            let a = own.read_packet().unwrap();
            let b = bridge.read_packet().unwrap();
            match (a, b) {
                (None, None) => break,
                (Some(a), Some(b)) => {
                    assert_eq!(
                        (a.stream, a.pts, a.dts, a.data.len(), md5(&a.data)),
                        (b.stream, b.pts, b.dts, b.data.len(), md5(&b.data)),
                        "{name} packet {count}"
                    );
                }
                _ => panic!("{name}: different packet counts after {count}"),
            }
            count += 1;
        }
        println!("{name}: {count} identical packets");
    }
}
