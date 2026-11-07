//! Deterministic mutation campaign for the VobSub parser and decoder.
//!
//! The corpus is the FATE `.idx`/`.sub` pair (when present in `target/fate`),
//! the first SPUs it contains, a synthetic MPEG-PS pack and a minimal SPU so
//! the campaign still has structure without external samples. Every input runs
//! under a watchdog: one input that does not finish within `PER_INPUT_LIMIT` is
//! written to `target/vobsub-fuzz-last-input.bin` and the test exits non-zero
//! instead of hanging.
//!
//! The normal suite runs a two-second smoke campaign; the 600-second campaign
//! is opt-in:
//!
//! ```text
//! RPV_FUZZ_SECS=600 nice -n 19 cargo test -j 4 -p rpv-vobsub --release \
//!     --test mutation mutation_campaign -- --ignored --nocapture
//! ```

use rpv_vobsub::{Decoder, Idx, SubFile};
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

/// "RPVVOBS0".
const SEED: u64 = 0x5250_5656_4f42_5330;
const PER_INPUT_LIMIT: Duration = Duration::from_secs(5);
const MAX_INPUT: usize = 1 << 16;
const MAX_PIXELS: usize = 4096 * 4096;
const REAL_SPUS: usize = 48;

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

fn area_bytes(x1: u16, x2: u16, y1: u16, y2: u16) -> [u8; 6] {
    [
        (x1 >> 4) as u8,
        (((x1 & 0x0f) << 4) | (x2 >> 8)) as u8,
        (x2 & 0xff) as u8,
        (y1 >> 4) as u8,
        (((y1 & 0x0f) << 4) | (y2 >> 8)) as u8,
        (y2 & 0xff) as u8,
    ]
}

/// One 2x2 two-bit SPU, valid by construction.
fn synthetic_spu() -> Vec<u8> {
    let mut data = vec![0, 0, 0, 4];
    data.extend_from_slice(&100u16.to_be_bytes());
    data.extend_from_slice(&0u16.to_be_bytes());
    data.push(0x03);
    data.extend_from_slice(&[0x32, 0x10]);
    data.push(0x04);
    data.extend_from_slice(&[0xff, 0xff]);
    data.push(0x05);
    data.extend_from_slice(&area_bytes(0, 1, 0, 1));
    data.push(0x06);
    let offsets = data.len();
    data.extend_from_slice(&[0, 0, 0, 0]);
    data.push(0xff);
    let first = data.len();
    data.push(0x90);
    let second = data.len();
    data.push(0x90);
    data[offsets..offsets + 2].copy_from_slice(&(first as u16).to_be_bytes());
    data[offsets + 2..offsets + 4].copy_from_slice(&(second as u16).to_be_bytes());
    let size = data.len() as u16;
    data[0..2].copy_from_slice(&size.to_be_bytes());
    data
}

/// A pack plus one private-stream PES packet holding the synthetic SPU.
fn synthetic_sub() -> Vec<u8> {
    let spu = synthetic_spu();
    let mut body = vec![0x80, 0x80, 0x05, 0x21, 0x00, 0x01, 0x00, 0x01, 0x20];
    body.extend_from_slice(&spu);
    let mut data = vec![0, 0, 1, 0xba];
    data.extend_from_slice(&[0x40; 10]);
    data.extend_from_slice(&[0, 0, 1, 0xbd]);
    data.extend_from_slice(&(body.len() as u16).to_be_bytes());
    data.extend_from_slice(&body);
    data
}

struct Corpus {
    spus: Vec<Vec<u8>>,
    idx: Vec<u8>,
    sub: Vec<u8>,
}

fn corpus(include_real: bool) -> Corpus {
    let mut spus = vec![synthetic_spu(), Vec::new()];
    let mut idx = b"# synthetic\nsize: 720x480\npalette: 000000, ffffff\n\
        id: en, index: 0\ntimestamp: 00:00:01:000, filepos: 000000000\n"
        .to_vec();
    let mut sub = synthetic_sub();

    if include_real {
        let root = workspace().join("target/fate/sub");
        let idx_path = root.join("vobsub.idx");
        let sub_path = root.join("vobsub.sub");
        if let (Ok(idx_bytes), Ok(sub_bytes)) = (fs::read(idx_path), fs::read(sub_path)) {
            idx = idx_bytes;
            sub = sub_bytes;
            if let Ok(parsed) = Idx::parse(&idx) {
                let reader = SubFile::new(&sub);
                if let Some(stream) = parsed.created_stream(0) {
                    for (at, entry) in stream.entries.iter().take(REAL_SPUS).enumerate() {
                        let end = stream
                            .entries
                            .get(at + 1)
                            .map_or(sub.len() as u64, |next| next.filepos);
                        let spu = reader.extract(stream.index, entry.filepos, end);
                        if !spu.is_empty() {
                            spus.push(spu);
                        }
                    }
                }
            }
        }
    }
    Corpus { spus, idx, sub }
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
        12 => {
            // Corrupt a big-endian length or offset field.
            if data.len() >= 4 {
                let at = (next(state) as usize) % (data.len() - 3);
                let value = (next(state) as u32).to_be_bytes();
                data[at..at + 4].copy_from_slice(&value);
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

fn check_set(set: &rpv_vobsub::DisplaySet) {
    assert!(set.rects.len() <= 1);
    for rect in &set.rects {
        let pixels = rect.width as usize * rect.height as usize;
        assert!(
            pixels <= MAX_PIXELS,
            "{}x{} rectangle",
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
    }
}

fn exercise(corpus: &Corpus, data: &[u8], state: &mut u64) {
    match next(state) % 4 {
        0 => {
            // One SPU, possibly after another packet so the cache is exercised.
            let mut decoder = Decoder::new(b"palette: 000000, 112233, 445566, 778899\n");
            let steps = 1 + (next(state) % 3) as usize;
            for _ in 0..steps {
                if let Some(set) = decoder.decode(data, (next(state) as i64) % 1_000_000) {
                    check_set(&set);
                }
            }
        }
        1 => {
            // A decoder built from the (mutated) index header.
            if let Ok(parsed) = Idx::parse(data) {
                assert!(parsed.creation_order.len() <= parsed.streams.len());
                for &position in &parsed.creation_order {
                    assert!(position < parsed.streams.len());
                }
                for stream in &parsed.streams {
                    assert!(stream.entries.windows(2).all(|pair| (
                        pair[0].filepos,
                        pair[0].pts_ms
                    ) <= (
                        pair[1].filepos,
                        pair[1].pts_ms
                    )));
                }
                let mut decoder = Decoder::from_idx(&parsed);
                if let Some(set) = decoder.decode(&corpus.spus[0], 0) {
                    check_set(&set);
                }
            }
        }
        2 => {
            // One SPU extracted from a mutated MPEG-PS range.
            let file = SubFile::new(data);
            let start = (next(state) as usize % data.len().max(1)) as u64;
            let end = start + (next(state) % 8192);
            let spu = file.extract(next(state) as u32 % 4, start, end);
            let mut decoder = Decoder::default();
            if let Some(set) = decoder.decode(&spu, 0) {
                check_set(&set);
            }
        }
        _ => {
            // A mutated index text driving extraction from the stable .sub.
            if let Ok(parsed) = Idx::parse(data)
                && let Some(stream) = parsed.created_stream(0)
                && let Some(entry) = stream.entries.first()
            {
                let end = stream
                    .entries
                    .get(1)
                    .map_or(corpus.sub.len() as u64, |next| next.filepos);
                let reader = SubFile::new(&corpus.sub);
                let spu = reader.extract(stream.index, entry.filepos, end);
                let mut decoder = Decoder::from_idx(&parsed);
                if let Some(set) = decoder.decode(&spu, entry.pts_ms) {
                    check_set(&set);
                }
            }
        }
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
                        "VobSub fuzz: one input did not finish in {limit:?}; wrote {} bytes to {}",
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
    let dump = workspace().join("target/vobsub-fuzz-last-input.bin");
    let watchdog = Watchdog::start(dump.clone(), PER_INPUT_LIMIT);
    let mut state = SEED;
    let started = Instant::now();
    let mut count = 0u64;
    let mut largest = 0usize;
    while started.elapsed() < Duration::from_secs(seconds) {
        let input = match next(&mut state) % 3 {
            0 => &corpus.spus[(next(&mut state) as usize) % corpus.spus.len()],
            1 => &corpus.idx,
            _ => &corpus.sub,
        };
        let mutated = Arc::new(mutate(input, &mut state));
        largest = largest.max(mutated.len());
        watchdog.begin(&mutated);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            exercise(&corpus, mutated.as_slice(), &mut state)
        }));
        if result.is_err() {
            let _ = fs::write(&dump, &*mutated);
            panic!(
                "seed={SEED:#x}, iteration={count}, input={} bytes (written to {})",
                mutated.len(),
                dump.display()
            );
        }
        count += 1;
    }
    println!(
        "seed={SEED:#x}; {count} mutations in {:.3} s; 0 panics; {} SPUs; idx {} bytes; sub {} bytes; largest input {largest} bytes",
        started.elapsed().as_secs_f64(),
        corpus.spus.len(),
        corpus.idx.len(),
        corpus.sub.len()
    );
}

#[test]
fn mutations_smoke() {
    campaign(2, false);
}

#[test]
#[ignore = "600-second deterministic VobSub mutation campaign"]
fn mutation_campaign() {
    campaign(seconds(600), true);
}
