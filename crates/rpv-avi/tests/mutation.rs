use rpv_avi::AviDemuxer;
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
            .is_some_and(|e| e.eq_ignore_ascii_case("avi"))
        {
            out.push(path);
        }
    }
}

fn corpus() -> Vec<Vec<u8>> {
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
    ] {
        let path = root.join("test-data").join(name);
        if path.exists() {
            paths.push(path);
        }
    }
    walk(&root.join("target/fate/avi"), &mut paths);
    paths
        .iter()
        .filter_map(|path| std::fs::read(path).ok())
        .filter(|data| data.len() <= 8 << 20)
        .collect()
}

#[test]
#[ignore = "generated external corpus; see docs/testing-external-corpora.md"]
fn mutation_smoke() {
    let corpus = corpus();
    if corpus.is_empty() {
        return;
    }
    let started = Instant::now();
    let mut state = 0x5250_5641_5649_3031u64;
    let mut count = 0;
    while started.elapsed() < Duration::from_secs(2) {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let mut data = corpus[(state % corpus.len() as u64) as usize].clone();
        for _ in 0..1 + state % 8 {
            let at = (state as usize) % data.len();
            data[at] ^= state as u8;
        }
        let result = std::panic::catch_unwind(|| {
            if let Ok(mut demux) = AviDemuxer::from_bytes(data) {
                for _ in 0..20_000 {
                    if !matches!(demux.read_packet(), Ok(Some(_))) {
                        break;
                    }
                }
                let _ = demux.seek(Duration::from_millis(500), SeekMode::Exact);
                let _ = demux.read_packet();
            }
        });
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
    let mut state = 0x5250_5641_5649_3031u64;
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
        let result = std::panic::catch_unwind(|| {
            if let Ok(mut demux) = AviDemuxer::from_bytes(data) {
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
        assert!(result.is_ok(), "seed=0x5250564156493031 iteration={count}");
        count += 1;
    }
    println!(
        "seed=0x5250564156493031; {count} mutations in {:.3} seconds; 0 panics",
        started.elapsed().as_secs_f64()
    );
}
