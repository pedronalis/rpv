use rpv_core::{Demuxer, SeekMode};
use rpv_flv::FlvDemuxer;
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
            .is_some_and(|e| e.eq_ignore_ascii_case("flv"))
        {
            out.push(path);
        }
    }
}

fn corpus() -> Vec<Vec<u8>> {
    let root = root();
    let mut paths = Vec::new();
    for name in [
        "flv-h264-aac.flv",
        "flv-h264-mp3.flv",
        "flv-hevc-aac.flv",
        "flv-h263-mp3.flv",
        "flv-truncated.flv",
    ] {
        paths.push(root.join("test-data/flv-asf").join(name));
    }
    walk(&root.join("target/fate/flv"), &mut paths);
    paths
        .iter()
        .filter_map(|path| std::fs::read(path).ok())
        .filter(|data| data.len() <= 8 << 20)
        .collect()
}

fn run(data: Vec<u8>) {
    if let Ok(mut demux) = FlvDemuxer::from_bytes(data) {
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
    let mut state = 0x5250_5646_4c56_3031u64;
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
    let mut state = 0x5250_5646_4c56_3031u64;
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
