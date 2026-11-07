use rpv_asf::AsfDemuxer;
use rpv_bridge::BridgeDemuxer;
use rpv_core::{Demuxer, Packet};
use std::{
    collections::HashMap,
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
            .is_some_and(|e| {
                matches!(
                    e.to_ascii_lowercase().as_str(),
                    "asf" | "wmv" | "wma"
                )
            })
        {
            out.push(path);
        }
    }
}

fn corpus() -> Vec<PathBuf> {
    let root = root();
    let mut paths = Vec::new();
    for name in [
        "asf-wmv2-wma2.wmv",
        "asf-wmv2-mp3.wmv",
        "asf-wmv1-wma2.wmv",
        "asf-wmv2-wma2-small.wmv",
        "asf-subpayloads.wmv",
    ] {
        let path = root.join("test-data/flv-asf").join(name);
        if path.exists() {
            paths.push(path);
        }
    }
    walk(&root.join("target/fate/asf"), &mut paths);
    // A real WMV from the media disk, read only. It exercises WMV3/VC-1 identification.
    let real = Path::new(
        "/media/SSD/Animes/Ghost in the Shell SAC/Extras/Ghost in the Shell Stand Alone Complex-Fan Disc Interval/Ghost in the Shell Stand Alone Complex-Fan Disc Interval.wmv",
    );
    if real.exists() {
        paths.push(real.to_path_buf());
    }
    paths.sort();
    paths
}

fn md5(data: &[u8]) -> String {
    rpv_bridge::md5(data)
}

fn compare(path: &Path) {
    let name = path.display().to_string();
    let mut own = AsfDemuxer::open(path).unwrap_or_else(|e| panic!("{name}: open: {e:?}"));
    let mut bridge = BridgeDemuxer::open(path).unwrap_or_else(|e| panic!("{name}: bridge: {e:?}"));
    assert_eq!(
        own.streams().len(),
        bridge.streams().len(),
        "{name}: stream count"
    );
    let mut bridge_to_own = HashMap::new();
    for (own, bridged) in own.streams().iter().zip(bridge.streams()) {
        assert_eq!(own.kind, bridged.kind, "{name}: stream {} kind", own.index);
        assert_eq!(
            own.codec, bridged.codec,
            "{name}: stream {} codec",
            own.index
        );
        assert_eq!(
            own.time_base, bridged.time_base,
            "{name}: stream {} time base",
            own.index
        );
        assert_eq!(
            own.language, bridged.language,
            "{name}: stream {} language",
            own.index
        );
        assert_eq!(
            (own.width, own.height),
            (bridged.width, bridged.height),
            "{name}: stream {} dimensions",
            own.index
        );
        assert_eq!(
            (own.sample_rate, own.channels),
            (bridged.sample_rate, bridged.channels),
            "{name}: stream {} audio layout",
            own.index
        );
        assert_eq!(
            md5(&own.extradata),
            md5(&bridged.extradata),
            "{name}: stream {} extradata ({} vs {} bytes)",
            own.index,
            own.extradata.len(),
            bridged.extradata.len()
        );
        bridge_to_own.insert(bridged.index, own.index);
    }
    match (own.duration(), bridge.duration()) {
        (Some(a), Some(b)) => assert!(
            a.abs_diff(b) <= Duration::from_millis(250),
            "{name}: duration {a:?} vs {b:?}"
        ),
        (a, b) => assert_eq!(a.is_some(), b.is_some(), "{name}: duration presence"),
    }
    let mut count = 0;
    loop {
        let bridge_packet = loop {
            match bridge.read_packet().unwrap() {
                Some(mut packet) => match bridge_to_own.get(&packet.stream) {
                    Some(&stream) => {
                        packet.stream = stream;
                        break Some(packet);
                    }
                    None => continue,
                },
                None => break None,
            }
        };
        match (own.read_packet().unwrap(), bridge_packet) {
            (None, None) => break,
            (Some(a), Some(b)) => assert_packet(&name, count, &a, &b),
            (a, b) => panic!(
                "{name}: different packet counts after {count} (native={}, bridge={})",
                a.is_some(),
                b.is_some()
            ),
        }
        count += 1;
    }
    println!("{name}: {count} identical packets");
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
fn packets_match_the_bridge() {
    let corpus = corpus();
    if corpus.is_empty() {
        eprintln!("skipping ASF oracle: no corpus generated");
        return;
    }
    for path in corpus {
        compare(&path);
    }
}
