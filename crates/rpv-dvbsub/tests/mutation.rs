//! Deterministic mutation campaign for the DVB subtitle decoder.
//!
//! The corpus is made of the payloads libavformat extracts from the FATE
//! `dvbsubtest_filter.ts` sample (once, into `target/dvbsub-corpus/`), two
//! small synthetic packets that exercise 2-bit and 8-bit pixel strings, and
//! the empty input. Every mutated input is decoded alone and inside a short
//! sequence, because page, region, object and palette caches live between
//! packets.
//!
//! Every input runs under a watchdog: one input that does not finish within
//! `PER_INPUT_LIMIT` is written to `target/dvbsub-fuzz-last-input.bin` and the
//! test exits non-zero instead of hanging. Each display set is checked for
//! bounded allocation and for RGBA lengths that match the rectangle size.
//!
//! The normal suite runs a two-second smoke campaign; the 600-second campaign
//! is opt-in:
//!
//! ```text
//! RPV_FUZZ_SECS=600 nice -n 19 cargo test -j 4 -p rpv-dvbsub --release \
//!     --test mutation mutation_campaign -- --ignored --nocapture
//! ```

mod common;

use common::{dump_packets, run, workspace};
use rpv_dvbsub::Decoder;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// "RPVDVBS1".
const SEED: u64 = 0x5250_5644_5642_5331;
const PER_INPUT_LIMIT: Duration = Duration::from_secs(5);
const MAX_INPUT: usize = 1 << 20;
/// `MAX_DISPLAY_RGBA` from the decoder.
const MAX_RECT_RGBA: usize = 64 << 20;
/// `MAX_REGION_PIXELS` from the decoder.
const MAX_REGION_PIXELS: usize = 320 * 1024 * 8 / 2;
const MAX_CORPUS_PACKETS: usize = 64;

fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

fn seconds(default: u64) -> u64 {
    ["RPV_FUZZ_SECS", "RPV_FUZZ_SECONDS"]
        .iter()
        .find_map(|name| std::env::var(name).ok())
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn segment(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![0x0f, kind, 0, 1];
    out.extend_from_slice(&(body.len() as u16).to_be_bytes());
    out.extend_from_slice(body);
    out
}

/// A 4x2 region with one object that fills both lines.
fn synthetic_packet(depth: u8, clut_depth: u8, string: &[u8]) -> Vec<u8> {
    let depth_code = if depth == 2 { 0x04 } else { 0x0c };
    let mut page = vec![1, 0x14]; // timeout 1, version 1, acquisition.
    page.extend_from_slice(&[0, 0]);
    page.extend_from_slice(&5u16.to_be_bytes());
    page.extend_from_slice(&6u16.to_be_bytes());
    let mut region = vec![0, 0];
    region.extend_from_slice(&4u16.to_be_bytes());
    region.extend_from_slice(&2u16.to_be_bytes());
    region.extend_from_slice(&[depth_code, 0, 0, 0]);
    region.extend_from_slice(&0x0042u16.to_be_bytes());
    region.extend_from_slice(&[0xc0, 0, 0, 0]);
    let clut = vec![0, 0, 0, clut_depth | 1, 235, 128, 128, 0];
    let mut object = 0x0042u16.to_be_bytes().to_vec();
    object.extend_from_slice(&[0, 0]);
    object.extend_from_slice(&(string.len() as u16).to_be_bytes());
    object.extend_from_slice(&0u16.to_be_bytes());
    object.extend_from_slice(string);
    [
        segment(0x10, &page),
        segment(0x11, &region),
        segment(0x12, &clut),
        segment(0x13, &object),
        segment(0x80, &[0]),
    ]
    .concat()
}

fn synthetic_corpus() -> Vec<Vec<u8>> {
    vec![
        // 2-bit literals and a run.
        synthetic_packet(2, 0x80, &[0x10, 0x6d, 0xb6, 0x00]),
        // 8-bit run.
        synthetic_packet(8, 0x20, &[0x12, 0x00, 0x84, 0x55, 0x00]),
    ]
}

/// Extracts the real packets once, through the oracle's dump mode, because
/// this workspace has no transport-stream demuxer of its own.
fn extract_real_packets(dir: &Path) -> bool {
    if dir.join(".complete").is_file() {
        return true;
    }
    let sample = workspace().join("target/fate/sub/dvbsubtest_filter.ts");
    if !sample.is_file() || fs::create_dir_all(dir).is_err() {
        return false;
    }
    let dumped = run(&["--dump", &sample.display().to_string(), "2"]);
    let packets = dump_packets(&dumped);
    if packets.is_empty() {
        return false;
    }
    for (index, (_, data)) in packets.iter().enumerate() {
        if fs::write(dir.join(format!("{index:03}.bin")), data).is_err() {
            return false;
        }
    }
    let _ = fs::write(dir.join(".complete"), b"");
    true
}

fn corpus(include_external: bool) -> Vec<Vec<u8>> {
    if !include_external {
        return synthetic_corpus()
            .into_iter()
            .chain(std::iter::once(Vec::new()))
            .collect();
    }
    let dir = workspace().join("target/dvbsub-corpus");
    extract_real_packets(&dir);
    let mut paths = Vec::new();
    if let Ok(entries) = fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("bin"))
            {
                paths.push(path);
            }
        }
    }
    paths.sort();
    let mut corpus: Vec<Vec<u8>> = paths
        .iter()
        .take(MAX_CORPUS_PACKETS)
        .filter_map(|path| fs::read(path).ok())
        .collect();
    corpus.extend(synthetic_corpus());
    // The empty input is mandatory and always present.
    corpus.push(Vec::new());
    corpus
}

fn insert(data: &[u8], at: usize, slice: &[u8], reps: usize) -> Vec<u8> {
    let extra = slice.len().saturating_mul(reps);
    let mut out = Vec::with_capacity(data.len().saturating_add(extra));
    out.extend_from_slice(&data[..at]);
    for _ in 0..reps {
        out.extend_from_slice(slice);
    }
    out.extend_from_slice(&data[at..]);
    out
}

fn mutate(base: &[u8], state: &mut u64) -> Vec<u8> {
    if base.is_empty() {
        let len = (next(state) % 256) as usize;
        return (0..len).map(|_| next(state) as u8).collect();
    }
    let mut data = base.to_vec();
    match next(state) % 16 {
        0..=6 => {
            for _ in 0..1 + next(state) % 16 {
                let at = (next(state) as usize) % data.len();
                data[at] ^= next(state) as u8;
            }
        }
        7 | 8 => {
            let len = (next(state) as usize) % data.len();
            data.truncate(len);
        }
        9 => {
            let start = (next(state) as usize) % data.len();
            let len = 1 + (next(state) as usize) % (data.len() - start);
            data.drain(start..start + len);
        }
        10 | 11 => {
            let start = (next(state) as usize) % data.len();
            let len = 1 + (next(state) as usize) % (data.len() - start).min(64);
            let slice = data[start..start + len].to_vec();
            let reps = 1 + (next(state) as usize) % 8;
            let at = (next(state) as usize) % (data.len() + 1);
            data = insert(&data, at, &slice, reps);
        }
        // Segment-length corruption: the decoder must trust only the bytes it
        // has and discard the packet rather than read past it.
        12 => {
            if data.len() >= 6 {
                let at = (next(state) as usize) % (data.len() - 5);
                data[at + 4] = next(state) as u8;
                data[at + 5] = next(state) as u8;
            }
        }
        13 => {
            let start = (next(state) as usize) % data.len();
            let len = 1 + (next(state) as usize) % (data.len() - start);
            let byte = next(state) as u8;
            data[start..start + len].fill(byte);
        }
        14 => {
            let len = (next(state) as usize) % 4096;
            data = (0..len).map(|_| next(state) as u8).collect();
        }
        _ => {
            for _ in 0..1 + next(state) % 4 {
                let at = (next(state) as usize) % data.len();
                data[at] ^= next(state) as u8;
            }
            let len = (next(state) as usize) % data.len();
            data.truncate(len);
        }
    }
    data.truncate(MAX_INPUT);
    data
}

/// Builds one case: the mutated packet, its position in the sequence and the
/// sequence length.
fn build_case(corpus: &[Vec<u8>], state: &mut u64) -> (Vec<u8>, usize, usize) {
    let start = (next(state) as usize) % corpus.len();
    let steps = match next(state) % 4 {
        0 => 1,
        1 => 2,
        _ => 6,
    };
    let mutated = mutate(&corpus[(start + steps - 1) % corpus.len()], state);
    (mutated, start, steps)
}

/// Feeds one mutated packet inside a short sequence and checks every rect.
fn exercise(corpus: &[Vec<u8>], mutated: &[u8], start: usize, steps: usize, state: &mut u64) {
    let mut decoder = Decoder::new();
    for step in 0..steps {
        let data = if step + 1 == steps {
            mutated
        } else {
            corpus[(start + step) % corpus.len()].as_slice()
        };
        let pts = (next(state) as i64) % 1_000_000_000;
        let Some(set) = decoder.decode(data, pts) else {
            continue;
        };
        let mut total = 0usize;
        for rect in &set.rects {
            let pixels = rect.width as usize * rect.height as usize;
            assert!(
                pixels <= MAX_REGION_PIXELS,
                "rect {}x{} is larger than the region limit",
                rect.width,
                rect.height
            );
            assert_eq!(
                rect.rgba.len(),
                pixels * 4,
                "rect {}x{} with {} RGBA bytes",
                rect.width,
                rect.height,
                rect.rgba.len()
            );
            total += rect.rgba.len();
        }
        assert!(
            total <= MAX_RECT_RGBA,
            "{} RGBA bytes from {} input bytes",
            total,
            data.len()
        );
    }
}

struct Watchdog {
    beat: Arc<AtomicU64>,
    current: Arc<Mutex<Option<Arc<Vec<u8>>>>>,
}

impl Watchdog {
    fn start(dump: PathBuf, limit: Duration) -> Self {
        let beat = Arc::new(AtomicU64::new(0));
        let current = Arc::new(Mutex::new(None));
        let watched_beat = Arc::clone(&beat);
        let watched_current = Arc::clone(&current);
        thread::spawn(move || {
            let mut last = watched_beat.load(Ordering::Relaxed);
            let mut started = Instant::now();
            loop {
                thread::sleep(Duration::from_millis(100));
                let now = watched_beat.load(Ordering::Relaxed);
                if now != last {
                    last = now;
                    started = Instant::now();
                } else if started.elapsed() >= limit {
                    let input: Arc<Vec<u8>> = watched_current
                        .lock()
                        .ok()
                        .and_then(|current| current.clone())
                        .unwrap_or_default();
                    let _ = fs::write(&dump, &*input);
                    eprintln!(
                        "DVB subtitle fuzz: one input did not finish in {:?}; wrote {} bytes to {}",
                        limit,
                        input.len(),
                        dump.display()
                    );
                    std::process::exit(3);
                }
            }
        });
        Self { beat, current }
    }

    fn begin(&self, data: &Arc<Vec<u8>>) {
        if let Ok(mut current) = self.current.lock() {
            *current = Some(Arc::clone(data));
        }
        self.beat.fetch_add(1, Ordering::Relaxed);
    }
}

fn campaign(seconds: u64, include_external: bool) {
    let corpus = corpus(include_external);
    let dump = workspace().join("target/dvbsub-fuzz-last-input.bin");
    let watchdog = Watchdog::start(dump.clone(), PER_INPUT_LIMIT);
    let mut state = SEED;
    let started = Instant::now();
    let mut count = 0u64;
    let mut largest = 0usize;
    while started.elapsed() < Duration::from_secs(seconds) {
        let (mutated, start, steps) = build_case(&corpus, &mut state);
        largest = largest.max(mutated.len());
        let data = Arc::new(mutated);
        watchdog.begin(&data);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            exercise(&corpus, data.as_slice(), start, steps, &mut state)
        }));
        if result.is_err() {
            let _ = fs::write(&dump, &*data);
            panic!(
                "seed={SEED:#x}, iteration={count}, input={} bytes (written to {})",
                data.len(),
                dump.display()
            );
        }
        count += 1;
    }
    println!(
        "seed={SEED:#x}; {count} mutations in {:.3} s; 0 panics; {} corpus entries; largest input {largest} bytes",
        started.elapsed().as_secs_f64(),
        corpus.len()
    );
}

#[test]
fn mutations_smoke() {
    campaign(2, false);
}

#[test]
#[ignore = "600-second deterministic DVB subtitle mutation campaign"]
fn mutation_campaign() {
    campaign(seconds(600), true);
}
