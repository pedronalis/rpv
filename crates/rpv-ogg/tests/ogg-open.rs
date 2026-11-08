use rpv_core::{Demuxer, SeekMode};
use rpv_ogg::OggDemuxer;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

fn samples() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/fate");
    let mut found = Vec::new();
    let mut stack = vec![root];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("ogg" | "ogv" | "opus")
            ) {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

fn compare(path: &Path) {
    let mut own = OggDemuxer::open(path).unwrap_or_else(|e| panic!("own open {path:?}: {e:?}"));
    let mut bridge = rpv_bridge::BridgeDemuxer::open(path)
        .unwrap_or_else(|e| panic!("bridge open {path:?}: {e:?}"));
    let a = own.streams();
    let b = bridge.streams();
    assert_eq!(a.len(), b.len(), "{path:?}: stream count");
    for (a, b) in a.iter().zip(b) {
        assert_eq!(a.index, b.index, "{path:?}: index");
        assert_eq!(a.kind, b.kind, "{path:?}: kind");
        assert_eq!(a.codec, b.codec, "{path:?}: codec");
        assert_eq!(a.time_base, b.time_base, "{path:?}: time base");
        assert_eq!(a.extradata, b.extradata, "{path:?}: extradata");
        assert_eq!(a.width, b.width, "{path:?}: width");
        assert_eq!(a.height, b.height, "{path:?}: height");
        assert_eq!(a.sample_rate, b.sample_rate, "{path:?}: sample rate");
        assert_eq!(a.channels, b.channels, "{path:?}: channels");
        assert_eq!(a.language, b.language, "{path:?}: language");
        assert_eq!(a.title, b.title, "{path:?}: title");
    }
    if own.link_count() > 1 {
        // A chained file is several logical streams in sequence: FFmpeg reports only the last
        // link's duration, while the demuxer sums every link.
        let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("read {path:?}: {e}"));
        let mut expected = 0.0f64;
        for (start, end) in own.link_ranges() {
            let mut link =
                rpv_bridge::BridgeDemuxer::from_bytes(&bytes[start as usize..end as usize])
                    .unwrap_or_else(|e| panic!("bridge link {start}..{end} of {path:?}: {e:?}"));
            let bases: Vec<_> = link
                .streams()
                .iter()
                .map(|s| (s.index, s.time_base))
                .collect();
            let mut played = 0.0f64;
            while let Some(packet) = link.read_packet().unwrap() {
                let Some((_, tb)) = bases.iter().find(|(index, _)| *index == packet.stream) else {
                    continue;
                };
                if let Some(end) = packet
                    .pts
                    .or(packet.dts)
                    .map(|pts| pts + packet.duration.unwrap_or(0))
                {
                    played = played.max(end as f64 * tb.num as f64 / tb.den as f64);
                }
            }
            expected += played;
        }
        let native = own.duration().map_or(0.0, |d| d.as_secs_f64());
        let video = own
            .streams()
            .iter()
            .any(|s| s.kind == rpv_core::StreamKind::Video);
        let tolerance = if video { 0.05 } else { 0.002 };
        assert!(
            (native - expected).abs() < tolerance,
            "{path:?}: summed duration {native:.6}s vs per-link oracle {expected:.6}s"
        );
    } else if let (Some(a), Some(b)) = (own.duration(), bridge.duration()) {
        let difference = a.abs_diff(b);
        assert!(
            difference < Duration::from_millis(2),
            "{path:?}: duration {a:?} vs {b:?}"
        );
    }
    let mut count = 0;
    loop {
        match (own.read_packet().unwrap(), bridge.read_packet().unwrap()) {
            (None, None) => break,
            (Some(a), Some(b)) => {
                assert_eq!(a.stream, b.stream, "{path:?}: packet {count} stream");
                assert_eq!(a.pts, b.pts, "{path:?}: packet {count} pts");
                assert_eq!(a.dts, b.dts, "{path:?}: packet {count} dts");
                assert_eq!(a.data.len(), b.data.len(), "{path:?}: packet {count} size");
                assert_eq!(
                    rpv_bridge::md5(&a.data),
                    rpv_bridge::md5(&b.data),
                    "{path:?}: packet {count} hash"
                );
            }
            (a, b) => panic!("{path:?}: packet {count}: own {a:?}, bridge {b:?}"),
        }
        count += 1;
    }
}

#[test]
#[ignore = "external corpus; see docs/testing-external-corpora.md"]
fn samples_match_the_oracle() {
    for path in samples() {
        compare(&path);
    }
    if let Some(path) = std::env::var_os("RPV_OGG_REAL") {
        compare(Path::new(&path));
    }
}

#[test]
#[ignore = "external corpus; see docs/testing-external-corpora.md"]
fn seek_lands_on_the_requested_audio() {
    let path = samples()
        .into_iter()
        .find(|p| p.file_name().is_some_and(|n| n == "1.0-test_small.ogg"));
    let Some(path) = path else { return };
    let mut demux = OggDemuxer::open(&path).unwrap();
    demux.seek(Duration::from_secs(3), SeekMode::Exact).unwrap();
    let packet = demux.read_packet().unwrap().unwrap();
    assert_eq!(packet.stream, 0);
    assert!(packet.pts.unwrap_or(0) >= 3 * 44_100 - 4096);
}

#[test]
#[ignore = "external corpus; see docs/testing-external-corpora.md"]
fn truncated_stream_opens_and_keeps_complete_packets() {
    let path = samples()
        .into_iter()
        .find(|p| p.file_name().is_some_and(|n| n == "bear.ogv"));
    let Some(path) = path else { return };
    let bytes = std::fs::read(&path).unwrap();
    let mut demux = OggDemuxer::from_bytes(bytes[..bytes.len() - 200].to_vec()).unwrap();
    let mut packets = 0;
    while demux.read_packet().unwrap().is_some() {
        packets += 1;
    }
    assert!(packets > 10, "{packets} complete packets survive the cut");
}

#[test]
#[ignore = "external corpus; see docs/testing-external-corpora.md"]
fn damaged_page_is_skipped() {
    let path = samples()
        .into_iter()
        .find(|p| p.file_name().is_some_and(|n| n == "1.0-test_small.ogg"));
    let Some(path) = path else { return };
    let mut bytes = std::fs::read(&path).unwrap();
    let at = bytes.len() / 2;
    bytes[at] ^= 0xff;
    let mut demux = OggDemuxer::from_bytes(bytes).unwrap();
    let mut packets = 0;
    while demux.read_packet().unwrap().is_some() {
        packets += 1;
    }
    assert!(packets > 100);
}
