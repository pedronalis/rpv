use rpv_core::{Demuxer, SeekMode};
use rpv_ts::TsDemuxer;
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
#[ignore = "generated external corpus; see docs/testing-external-corpora.md"]
fn truncation_and_seek_are_bounded() {
    let path = root().join("test-data/ts-h264-aac.ts");
    let Ok(bytes) = std::fs::read(&path) else {
        return;
    };
    for len in [0, 1, 7, 188, 389, bytes.len() / 2, bytes.len() - 1] {
        if let Ok(mut demux) = TsDemuxer::from_bytes(bytes[..len].to_vec()) {
            for _ in 0..10_000 {
                if !matches!(demux.read_packet(), Ok(Some(_))) {
                    break;
                }
            }
            let _ = demux.seek(Duration::from_millis(500), SeekMode::Exact);
            let _ = demux.read_packet();
        }
    }
    let mut demux = TsDemuxer::from_bytes(bytes).unwrap();
    demux.seek(Duration::from_secs(1), SeekMode::Exact).unwrap();
    assert!(demux.read_packet().unwrap().is_some());
}

fn corpus() -> Vec<Vec<u8>> {
    let root = root();
    [
        "test-data/ts-h264-aac.ts",
        "test-data/ts-h264-aac.m2ts",
        "test-data/ts-hevc-ac3.ts",
        "test-data/ts-mpeg2-mp2.ts",
        "test-data/ts-eac3.ts",
        "test-data/ts-dts.ts",
        "target/fate/mpegts/h264small.ts",
        "target/fate/mpegts/dovi-p7.ts",
        "target/fate/mpegts/pmtchange.ts",
        "target/fate/mpegts/loewe.ts",
        "target/fate/dts/dts.ts",
        "target/fate/ac3/mp3ac325-4864-small.ts",
        "target/fate/aac/latm_stereo_to_51.ts",
        "target/fate/sub/dvbsubtest_filter.ts",
        "target/fate/sub/aribcaption_clear.ts",
        "target/fate/sub/aribcaption_ruby.ts",
        "test-data/ts-pgs.ts",
        "test-data/ts-truehd.ts",
    ]
    .iter()
    .filter_map(|name| std::fs::read(root.join(name)).ok())
    .collect()
}

#[test]
#[ignore = "600-second deterministic mutation campaign"]
fn mutation_campaign() {
    const SEED: u64 = 0x52505654_53303031;
    let seconds = std::env::var("RPV_FUZZ_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(600);
    let corpus = corpus();
    assert!(!corpus.is_empty(), "no TS corpus available");
    let mut state = SEED;
    fn next(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }
    let started = Instant::now();
    let mut count = 0u64;
    while started.elapsed() < Duration::from_secs(seconds) {
        let mut data = corpus[(next(&mut state) % corpus.len() as u64) as usize].clone();
        for _ in 0..1 + next(&mut state) % 16 {
            let at = (next(&mut state) % data.len() as u64) as usize;
            data[at] ^= next(&mut state) as u8;
        }
        if next(&mut state).is_multiple_of(4) {
            let len = next(&mut state) % data.len() as u64;
            data.truncate(len as usize);
        }
        let result = std::panic::catch_unwind(|| {
            if let Ok(mut demux) = TsDemuxer::from_bytes(data) {
                for _ in 0..20_000 {
                    if !matches!(demux.read_packet(), Ok(Some(_))) {
                        break;
                    }
                }
                let _ = demux.seek(Duration::from_millis(500), SeekMode::Exact);
                let _ = demux.read_packet();
                let _ = demux.seek(Duration::from_millis(200), SeekMode::Keyframe);
                let _ = demux.read_packet();
            }
        });
        assert!(result.is_ok(), "seed={SEED:#x} iteration={count}");
        count += 1;
    }
    println!(
        "seed={SEED:#x}; {count} mutations in {:.3} seconds; 0 panics",
        started.elapsed().as_secs_f64()
    );
}
