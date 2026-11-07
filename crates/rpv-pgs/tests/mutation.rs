//! Deterministic mutation campaign for the PGS decoder.
//!
//! The corpus is made of real Matroska PGS packets extracted once from a Blu-ray remux into
//! `target/pgs-corpus/`, a minimal synthetic display set (so the campaign still has structure
//! when `/media/SSD` is absent) and the empty packet. Every mutated input is decoded both alone
//! and inside a short epoch, because palette and object caches live between packets.
//!
//! Every input runs under a watchdog: one input that does not finish within `PER_INPUT_LIMIT`
//! is written to `target/pgs-fuzz-last-input.bin` and the test exits non-zero instead of
//! hanging. Each display set is also checked for bounded allocation: at most two composition
//! references of `MAX_OBJECT_PIXELS` pixels each.
//!
//! The normal suite runs a two-second smoke campaign; the 600-second campaign is opt-in:
//!
//! ```text
//! RPV_FUZZ_SECS=600 nice -n 19 cargo test -j 4 -p rpv-pgs --release \
//!     --test mutation mutation_campaign -- --ignored --nocapture
//! ```

use rpv_core::{Codec, Demuxer, StreamKind};
use rpv_mkv::MkvDemuxer;
use rpv_pgs::Decoder;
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

/// "RPVPGS01".
const SEED: u64 = 0x5250_5650_4753_3031;
const PER_INPUT_LIMIT: Duration = Duration::from_secs(5);
const MAX_INPUT: usize = 1 << 20;
/// `MAX_OBJECT_PIXELS` from the decoder, in RGBA bytes. Two references per display set.
const MAX_RECT_RGBA: usize = (16 << 20) * 4;
const REAL_PACKETS: usize = 48;

const MOVIE: &str = "/media/SSD/Filmes/Videodrome (1983) (1080p BluRay x265 HEVC 10bit AAC 1.0 Silence)/Videodrome (1983) (1080p BluRay x265 Silence).mkv";

fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn seconds(default: u64) -> u64 {
    ["RPV_FUZZ_SECS", "RPV_FUZZ_SECONDS"]
        .iter()
        .find_map(|name| std::env::var(name).ok())
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn segment(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![kind];
    out.extend_from_slice(&(body.len() as u16).to_be_bytes());
    out.extend_from_slice(body);
    out
}

/// One 1x1-object display set, valid by construction.
fn synthetic_packet() -> Vec<u8> {
    let mut presentation = Vec::new();
    presentation.extend_from_slice(&1920u16.to_be_bytes());
    presentation.extend_from_slice(&1080u16.to_be_bytes());
    presentation.push(0x10);
    presentation.extend_from_slice(&1u16.to_be_bytes());
    presentation.push(0);
    presentation.push(0);
    presentation.push(0);
    presentation.push(1);
    presentation.extend_from_slice(&1u16.to_be_bytes());
    presentation.push(0);
    presentation.push(0);
    presentation.extend_from_slice(&100u16.to_be_bytes());
    presentation.extend_from_slice(&200u16.to_be_bytes());

    let palette = vec![0, 0, 1, 128, 128, 128, 255];
    let object = vec![0, 1, 0, 0xc0, 0, 0, 5, 0, 1, 0, 1, 1];
    [
        segment(0x16, &presentation),
        segment(0x14, &palette),
        segment(0x15, &object),
        segment(0x80, &[]),
    ]
    .concat()
}

/// Extracts the first real packets of one stream, once. Later campaigns reuse the directory.
fn extract_real_packets(dir: &Path) -> bool {
    if dir.join(".complete").is_file() {
        return true;
    }
    if fs::create_dir_all(dir).is_err() {
        return false;
    }
    let path = Path::new(MOVIE);
    if !path.is_file() {
        return false;
    }
    let Ok(mut demuxer) = MkvDemuxer::open(path) else {
        return false;
    };
    let Some(stream) = demuxer
        .streams()
        .iter()
        .find(|stream| stream.kind == StreamKind::Subtitle && stream.codec == Codec::Pgs)
        .cloned()
    else {
        return false;
    };
    let mut written = 0;
    while written < REAL_PACKETS {
        match demuxer.read_packet() {
            Ok(Some(packet)) if packet.stream == stream.index => {
                if packet.data.is_empty() {
                    continue;
                }
                if fs::write(dir.join(format!("{written:03}.bin")), &packet.data).is_err() {
                    return written > 0;
                }
                written += 1;
            }
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => break,
        }
    }
    if written > 0 {
        let _ = fs::write(dir.join(".complete"), b"");
    }
    written > 0
}

fn corpus(include_real: bool) -> Vec<Vec<u8>> {
    if !include_real {
        return vec![synthetic_packet(), Vec::new()];
    }
    let root = workspace();
    if include_real {
        extract_real_packets(&root.join("target/pgs-corpus"));
    }
    let mut paths = Vec::new();
    for dir in [root.join("target/pgs-corpus"), root.join("test-data")] {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|ext| {
                ext.eq_ignore_ascii_case("bin") || ext.eq_ignore_ascii_case("sup")
            }) {
                paths.push(path);
            }
        }
    }
    paths.sort();
    let mut corpus: Vec<Vec<u8>> = paths
        .iter()
        .filter_map(|path| fs::read(path).ok())
        .collect();
    corpus.push(synthetic_packet());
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
        // Segment-length corruption: the decoder must trust only the bytes it has.
        12 => {
            if data.len() >= 3 {
                let at = (next(state) as usize) % (data.len() - 2);
                data[at + 1] = next(state) as u8;
                data[at + 2] = next(state) as u8;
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

/// Builds one case: the mutated packet, its position in the epoch and the epoch length.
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

/// Feeds one mutated packet inside a short epoch and checks every emitted rectangle.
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
        assert!(set.rects.len() <= 2);
        let mut total = 0usize;
        for rect in &set.rects {
            let expected = rect.width as usize * rect.height as usize * 4;
            assert_eq!(
                rect.rgba.len(),
                expected,
                "rect {}x{} with {} RGBA bytes",
                rect.width,
                rect.height,
                rect.rgba.len()
            );
            total += rect.rgba.len();
        }
        assert!(
            total <= 2 * MAX_RECT_RGBA,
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
                        "PGS fuzz: one input did not finish in {:?}; wrote {} bytes to {}",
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

fn campaign(seconds: u64, include_real: bool) {
    let corpus = corpus(include_real);
    let dump = workspace().join("target/pgs-fuzz-last-input.bin");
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
#[ignore = "600-second deterministic PGS mutation campaign"]
fn mutation_campaign() {
    campaign(seconds(600), true);
}
