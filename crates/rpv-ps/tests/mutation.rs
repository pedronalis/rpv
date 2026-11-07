//! Deterministic mutation campaign: no panic, no hang, every read bounded.
use rpv_core::{Demuxer, SeekMode};
use rpv_ps::PsDemuxer;
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn corpus(include_external: bool) -> Vec<Vec<u8>> {
    if !include_external {
        return vec![include_bytes!("data/tiny.vob").to_vec()];
    }
    let root = root();
    let mut paths: Vec<PathBuf> = Vec::new();
    for name in [
        "target/fate/mpegps/pcm_aud.mpg",
        "target/fate/mpeg2/dvd_single_frame.vob",
        "target/fate/sub/vobsub.sub",
        "target/ps-fixtures/ps-ac3.vob",
        "target/ps-fixtures/ps-mpeg1.mpg",
    ] {
        let path = root.join(name);
        if path.exists() {
            paths.push(path);
        }
    }
    paths
        .iter()
        .filter_map(|path| std::fs::read(path).ok())
        .filter(|data| data.len() <= 8 << 20)
        .collect()
}

fn mutate(corpus: &[Vec<u8>], state: &mut u64) -> Vec<u8> {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    let mut data = corpus[(*state % corpus.len() as u64) as usize].clone();
    for _ in 0..1 + *state % 16 {
        let at = (*state as usize) % data.len();
        data[at] ^= *state as u8;
    }
    if state.is_multiple_of(3) {
        let len = (*state as usize) % data.len();
        data.truncate(len);
    }
    data
}

fn exercise(data: Vec<u8>) {
    if let Ok(mut demux) = PsDemuxer::from_bytes(data) {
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
}

#[test]
fn mutation_smoke() {
    let corpus = corpus(false);
    if corpus.is_empty() {
        return;
    }
    let started = Instant::now();
    let mut state = 0x5250_5650_5330_3031u64;
    let mut count = 0u64;
    while started.elapsed() < Duration::from_secs(2) {
        let data = mutate(&corpus, &mut state);
        let result = std::panic::catch_unwind(|| exercise(data));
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
    let corpus = corpus(true);
    if corpus.is_empty() {
        return;
    }
    let started = Instant::now();
    let mut state = 0x5250_5650_5330_3031u64;
    let mut count = 0u64;
    while started.elapsed() < Duration::from_secs(seconds) {
        let data = mutate(&corpus, &mut state);
        let result = std::panic::catch_unwind(|| exercise(data));
        assert!(result.is_ok(), "seed=0x5250565053303031 iteration={count}");
        count += 1;
    }
    println!(
        "seed=0x5250565053303031; {count} mutations in {:.3} seconds; 0 panics",
        started.elapsed().as_secs_f64()
    );
}
