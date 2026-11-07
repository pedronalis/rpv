//! Packet-level comparison against the FFmpeg bridge and the FATE transport-stream samples.
//!
//! Stream dimensions and audio parameters are deliberately not compared: in MPEG-TS they are not
//! carried by the container, FFmpeg derives them by probing the elementary stream. Codec, kind,
//! time base, language and every packet (stream, PTS, DTS, size, hash) are compared.
use rpv_bridge::BridgeDemuxer;
use rpv_core::{Codec, Demuxer};
use rpv_ts::TsDemuxer;
use std::{collections::HashSet, path::Path, time::Duration};

fn fixture(name: &str) -> Option<std::path::PathBuf> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../test-data")
        .join(name);
    path.exists().then_some(path)
}

fn fate(name: &str) -> Option<std::path::PathBuf> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/fate")
        .join(name);
    path.exists().then_some(path)
}

fn compatible(a: &Codec, b: &Codec) -> bool {
    a == b
        || matches!(
            (a, b),
            (Codec::Aac, Codec::Other(name)) | (Codec::Other(name), Codec::Aac)
                if name == "aac_latm"
        )
        || matches!(
            (a, b),
            (Codec::Mp3, Codec::Other(name)) | (Codec::Other(name), Codec::Mp3)
                if name == "mp2"
        )
}

/// MPEG audio is the same splitter whether FFmpeg calls the probed stream `mp2` or `mp3`.
fn packets_comparable(a: &Codec, b: &Codec) -> bool {
    a == b
        || matches!(
            (a, b),
            (Codec::Mp3, Codec::Other(name)) | (Codec::Other(name), Codec::Mp3)
                if name == "mp2"
        )
        || matches!(
            (a, b),
            (Codec::Aac, Codec::Other(name)) | (Codec::Other(name), Codec::Aac)
                if name == "aac_latm"
        )
}

fn compare(name: &str, path: &Path) {
    let mut own = TsDemuxer::open(path).unwrap_or_else(|e| panic!("{name}: open native: {e:?}"));
    let mut bridge =
        BridgeDemuxer::open(path).unwrap_or_else(|e| panic!("{name}: open bridge: {e:?}"));
    assert_eq!(
        own.streams().len(),
        bridge.streams().len(),
        "{name}: stream count"
    );
    // FFmpeg may expose a data stream that the bridge drops; it keeps the raw AVStream
    // index, so pair the streams by position and translate packet indices.
    let mut bridge_to_own = std::collections::HashMap::new();
    for (a, b) in own.streams().iter().zip(bridge.streams()) {
        assert_eq!(a.kind, b.kind, "{name}: stream {} kind", a.index);
        assert!(
            compatible(&a.codec, &b.codec),
            "{name}: stream {} codec {:?} vs {:?}",
            a.index,
            a.codec,
            b.codec
        );
        assert_eq!(
            a.time_base, b.time_base,
            "{name}: stream {} time base",
            a.index
        );
        assert_eq!(
            a.language, b.language,
            "{name}: stream {} language",
            a.index
        );
        assert_eq!(a.default, b.default, "{name}: stream {} default", a.index);
        assert_eq!(a.forced, b.forced, "{name}: stream {} forced", a.index);
        bridge_to_own.insert(b.index, a.index);
    }

    let comparable: HashSet<u32> = own
        .streams()
        .iter()
        .zip(bridge.streams())
        .filter(|(a, b)| packets_comparable(&a.codec, &b.codec))
        .map(|(a, _)| a.index)
        .collect();

    let mut count = 0usize;
    let mut skipped = 0usize;
    loop {
        let own_packet = loop {
            match own.read_packet().unwrap() {
                Some(packet) if !comparable.contains(&packet.stream) => continue,
                other => break other,
            }
        };
        let bridge_packet = loop {
            match bridge.read_packet().unwrap() {
                Some(mut packet) => match bridge_to_own.get(&packet.stream) {
                    Some(&stream) if comparable.contains(&stream) => {
                        packet.stream = stream;
                        break Some(packet);
                    }
                    _ => {
                        skipped += 1;
                        continue;
                    }
                },
                None => break None,
            }
        };
        match (own_packet, bridge_packet) {
            (None, None) => break,
            (Some(a), Some(b)) => {
                assert_eq!(
                    (
                        a.stream,
                        a.pts,
                        a.dts,
                        a.data.len(),
                        rpv_bridge::md5(&a.data)
                    ),
                    (
                        b.stream,
                        b.pts,
                        b.dts,
                        b.data.len(),
                        rpv_bridge::md5(&b.data)
                    ),
                    "{name}: packet {count}"
                );
                assert_eq!(a.keyframe, b.keyframe, "{name}: packet {count} keyframe");
                count += 1;
            }
            (a, b) => panic!(
                "{name}: packet count differs after {count}: native={:?} bridge={:?}",
                a.map(|p| (p.stream, p.pts, p.data.len())),
                b.map(|p| (p.stream, p.pts, p.data.len()))
            ),
        }
    }
    println!("{name}: {count} identical packets ({skipped} bridge packets skipped)");
}

#[test]
#[ignore = "generated external corpus; see docs/testing-external-corpora.md"]
fn synthetic_fixtures_match_ffmpeg() {
    for name in [
        "ts-h264-aac.ts",
        "ts-h264-aac.m2ts",
        "ts-hevc-ac3.ts",
        "ts-mpeg2-mp2.ts",
        "ts-eac3.ts",
        "ts-dts.ts",
        "ts-trunc-100.ts",
        "ts-trunc-1000.ts",
        "ts-trunc-5000.ts",
    ] {
        if let Some(path) = fixture(name) {
            compare(name, &path);
        }
    }
}

#[test]
#[ignore = "external corpus; see docs/testing-external-corpora.md"]
fn fate_samples_match_ffmpeg() {
    for name in [
        "mpegts/h264small.ts",
        "mpegts/dovi-p7.ts",
        "mpegts/pmtchange.ts",
        "mpegts/mpegts_sdt_data_stream.ts",
        "mpegts/id3.ts",
        "mpegts/loewe.ts",
        "dts/dts.ts",
        "ac3/mp3ac325-4864-small.ts",
        "aac/latm_stereo_to_51.ts",
        "sub/dvbsubtest_filter.ts",
        "sub/aribcaption_clear.ts",
        "sub/aribcaption_ruby.ts",
        "sub/scte20.ts",
    ] {
        if let Some(path) = fate(name) {
            compare(name, &path);
        }
    }
}

#[test]
#[ignore = "generated external corpus; see docs/testing-external-corpora.md"]
fn seeking_keeps_the_timeline_after_a_keyframe() {
    let Some(path) = fixture("ts-h264-aac.ts") else {
        return;
    };
    let mut reference = TsDemuxer::open(&path).unwrap();
    let mut all = Vec::new();
    while let Some(packet) = reference.read_packet().unwrap() {
        all.push(packet);
    }
    let target = Duration::from_secs(1);
    let base = all
        .iter()
        .find(|p| p.stream == 0)
        .and_then(|p| p.pts)
        .unwrap_or(0);
    let mut demuxer = TsDemuxer::open(&path).unwrap();
    demuxer.seek(target, rpv_core::SeekMode::Keyframe).unwrap();
    // The keyframe packet is the anchor; an audio packet from the same neighbourhood may come
    // first, which is harmless for playback.
    let first = loop {
        let packet = demuxer.read_packet().unwrap().expect("packet after seek");
        if packet.stream == 0 {
            break packet;
        }
    };
    assert!(first.keyframe);
    assert!(first.pts.unwrap() <= base + 90_000);
    // Everything read after the keyframe must be a suffix of the sequential timeline.
    let mut expected = all
        .iter()
        .position(|p| p.stream == first.stream && p.pts == first.pts && p.data == first.data)
        .expect("seeked packet exists in the timeline");
    let mut seen = vec![first];
    while let Some(packet) = demuxer.read_packet().unwrap() {
        seen.push(packet);
    }
    for packet in seen {
        let reference_packet = &all[expected];
        assert_eq!(
            (packet.stream, packet.pts, packet.data.len()),
            (
                reference_packet.stream,
                reference_packet.pts,
                reference_packet.data.len()
            )
        );
        expected += 1;
    }
    assert_eq!(expected, all.len());
}
