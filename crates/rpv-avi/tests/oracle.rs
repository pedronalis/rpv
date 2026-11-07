use rpv_avi::AviDemuxer;
use rpv_bridge::BridgeDemuxer;
use rpv_core::{Demuxer, Packet};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk(&path, out);
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("avi"))
        {
            out.push(path);
        }
    }
}

fn corpus() -> Vec<PathBuf> {
    let root = root();
    let mut paths = Vec::new();
    for name in [
        "gen-mpeg4-mp3.avi",
        "gen-mpeg4-ac3.avi",
        "gen-mpeg4-pcm.avi",
        "gen-h264-mp3vbr.avi",
        "gen-mjpeg-pcm.avi",
        "avi-noindex.avi",
        "avi-truncated.avi",
        "avi-opendml.avi",
    ] {
        let path = root.join("test-data").join(name);
        if path.exists() {
            paths.push(path);
        }
    }
    walk(&root.join("target/fate/avi"), &mut paths);
    paths.sort();
    paths
}

fn md5(data: &[u8]) -> String {
    rpv_bridge::md5(data)
}

fn compare(path: &Path) {
    let mut own =
        AviDemuxer::open(path).unwrap_or_else(|e| panic!("{}: open: {e:?}", path.display()));
    let mut bridge =
        BridgeDemuxer::open(path).unwrap_or_else(|e| panic!("{}: bridge: {e:?}", path.display()));
    let name = path.display().to_string();
    assert_eq!(
        own.streams().len(),
        bridge.streams().len(),
        "{name}: streams"
    );
    for (a, b) in own.streams().iter().zip(bridge.streams()) {
        assert_eq!(a.kind, b.kind, "{name}: stream {} kind", a.index);
        assert_eq!(a.codec, b.codec, "{name}: stream {} codec", a.index);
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
        assert_eq!(
            (a.width, a.height, a.sample_rate, a.channels),
            (b.width, b.height, b.sample_rate, b.channels),
            "{name}: stream {} dimensions",
            a.index
        );
        assert_eq!(
            md5(&a.extradata),
            md5(&b.extradata),
            "{name}: stream {} extradata ({} vs {} bytes)",
            a.index,
            a.extradata.len(),
            b.extradata.len()
        );
    }
    if let (Some(a), Some(b)) = (own.duration(), bridge.duration()) {
        let delta = a.abs_diff(b);
        assert!(
            delta <= Duration::from_millis(250),
            "{name}: duration {a:?} vs {b:?}"
        );
    } else {
        assert_eq!(
            own.duration().is_some(),
            bridge.duration().is_some(),
            "{name}: duration presence"
        );
    }
    let mut count = 0;
    loop {
        let a = own.read_packet().unwrap();
        let b = bridge.read_packet().unwrap();
        match (a, b) {
            (None, None) => break,
            (Some(a), Some(b)) => assert_packet(&name, count, &a, &b),
            _ => panic!("{name}: different packet counts after {count}"),
        }
        count += 1;
    }
    println!("{}: {count} identical packets", path.display());
}

fn assert_packet(name: &str, count: usize, a: &Packet, b: &Packet) {
    assert_eq!(
        (a.stream, a.pts, a.dts, a.data.len(), md5(&a.data)),
        (b.stream, b.pts, b.dts, b.data.len(), md5(&b.data)),
        "{name}: packet {count}"
    );
    assert_eq!(a.keyframe, b.keyframe, "{name}: packet {count} keyframe");
}

#[test]
#[ignore = "generated external corpus; see docs/testing-external-corpora.md"]
fn packets_match_the_bridge() {
    let corpus = corpus();
    if corpus.is_empty() {
        eprintln!("skipping AVI oracle: no corpus generated");
        return;
    }
    for path in corpus {
        compare(&path);
    }
}

#[test]
#[ignore = "external corpus; see docs/testing-external-corpora.md"]
fn packed_divx_frames_split_like_the_ffmpeg_filter() {
    let path = root().join("target/fate/avi/mpeg4/packed_bframes.avi");
    if !path.exists() {
        return;
    }
    let mut demux = AviDemuxer::open_unpacked(&path).unwrap();
    let mut actual = Vec::new();
    while let Some(packet) = demux.read_packet().unwrap() {
        actual.push((packet.data.len(), crc32(&packet.data)));
    }
    // Sizes and CRC-32 of `ffmpeg -c copy -bsf:v mpeg4_unpack_bframes` output.
    let expected = [
        (9342, 0xba803866),
        (3965, 0x4aa90531),
        (880, 0xeed7d660),
        (834, 0x1b4c2697),
        (2848, 0x56a12022),
        (702, 0x17a8967d),
        (814, 0x87ac4b92),
        (2844, 0x484bb47b),
        (599, 0x8c75085c),
        (582, 0x597588ae),
        (7748, 0x661035c9),
        (1970, 0xcb1f3e64),
        (6427, 0x134cd937),
        (9753, 0x4882f235),
        (6147, 0x9c3ef6d6),
    ];
    assert_eq!(actual, expected);
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}
