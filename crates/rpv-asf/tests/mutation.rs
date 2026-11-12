use rpv_asf::AsfDemuxer;
use rpv_core::{Demuxer, SeekMode};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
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
            .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "asf" | "wmv" | "wma"))
        {
            out.push(path);
        }
    }
}

fn corpus() -> Vec<Vec<u8>> {
    let root = root();
    let mut paths = Vec::new();
    for name in [
        "asf-wmv2-wma2.wmv",
        "asf-wmv2-mp3.wmv",
        "asf-wmv1-wma2.wmv",
        "asf-wmv2-wma2-small.wmv",
        "asf-subpayloads.wmv",
        "asf-truncated.wmv",
    ] {
        paths.push(root.join("test-data/flv-asf").join(name));
    }
    walk(&root.join("target/fate/asf"), &mut paths);
    walk(&root.join("crates/rpv-asf/tests/data"), &mut paths);
    paths
        .iter()
        .filter_map(|path| std::fs::read(path).ok())
        .filter(|data| data.len() <= 8 << 20)
        .collect()
}

fn run(data: Vec<u8>) {
    if let Ok(mut demux) = AsfDemuxer::from_bytes(data) {
        for i in 0..2_000 {
            if !matches!(demux.read_packet(), Ok(Some(_))) {
                break;
            }
            if i == 1000 {
                let _ = demux.seek(Duration::from_millis(700), SeekMode::Keyframe);
            }
        }
        let _ = demux.seek(Duration::from_millis(100), SeekMode::Exact);
        let _ = demux.read_packet();
    }
}

#[test]
#[ignore = "external FLV/ASF corpus; see docs/testing-external-corpora.md"]
fn mutation_smoke() {
    let corpus = corpus();
    if corpus.is_empty() {
        return;
    }
    let started = Instant::now();
    let mut state = 0x5250_5641_5346_3031u64;
    let mut count = 0u64;
    while started.elapsed() < Duration::from_secs(2) {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let mut data = corpus[(state % corpus.len() as u64) as usize].clone();
        for _ in 0..1 + state % 16 {
            let at = (state as usize) % data.len();
            data[at] ^= state as u8;
        }
        if state.is_multiple_of(4) {
            let len = (state as usize) % data.len();
            data.truncate(len);
        }
        let result = std::panic::catch_unwind(|| run(data));
        assert!(result.is_ok(), "iteration {count}");
        count += 1;
    }
    println!("{count} mutations, 0 panics");
}

#[test]
#[ignore = "600-second deterministic mutation campaign"]
fn mutation_campaign() {
    let seconds = std::env::var("RPV_FUZZ_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(600);
    let corpus = corpus();
    if corpus.is_empty() {
        return;
    }
    let started = Instant::now();
    let mut state = 0x5250_5641_5346_3031u64;
    let mut count = 0u64;
    while started.elapsed() < Duration::from_secs(seconds) {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let mut data = corpus[(state % corpus.len() as u64) as usize].clone();
        for _ in 0..1 + state % 16 {
            let at = (state as usize) % data.len();
            data[at] ^= state as u8;
        }
        if state.is_multiple_of(4) {
            let len = (state as usize) % data.len();
            data.truncate(len);
        }
        let result = std::panic::catch_unwind(|| run(data));
        assert!(result.is_ok(), "iteration {count}");
        count += 1;
    }
    println!("{count} mutations in {seconds}s, 0 panics");
}
