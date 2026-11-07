//! Deterministic mutation campaign for the ASS/SSA parser.
//!
//! The corpus is made of the checked-in fixture, every `.ass` under `test-data/` (when the
//! generated sample directory exists) and real subtitle tracks extracted once from the
//! episodes listed in `real_episodes.rs` into `target/ass-corpus/`. An empty input is always
//! part of the corpus, as required by the repository's fuzz rule.
//!
//! The campaign mutates bytes only: bit flips, truncation, slice deletion, slice duplication,
//! long runs of a short slice (the structural case that used to nest `\t(...)` without bound)
//! and fully random payloads. Every input is parsed under a watchdog: an input that does not
//! finish within `PER_INPUT_LIMIT` is written to `target/ass-fuzz-last-input.ass` and the test
//! exits non-zero instead of hanging.
//!
//! The normal suite runs a two-second smoke campaign; the 600-second campaign is opt-in:
//!
//! ```text
//! RPV_FUZZ_SECS=600 nice -n 19 cargo test -j 4 -p rpv-ass --release \
//!     --test mutation mutation_campaign -- --ignored --nocapture
//! ```

use rpv_ass::{parse_script, parse_text};
use rpv_core::{Codec, Demuxer, StreamKind};
use rpv_mkv::MkvDemuxer;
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

/// "RPVASS01".
const SEED: u64 = 0x5250_5641_5353_3031;
/// No single input may keep the campaign busy for longer than this.
const PER_INPUT_LIMIT: Duration = Duration::from_secs(5);
/// Maximum size of one mutated input, so the campaign spends time parsing instead of copying.
const MAX_INPUT: usize = 1 << 20;

const EPISODES: &[&str] = &[
    "/media/SSD/Animes/GNOSIA.S01.1080p.CR.WEB-DL.AAC2.0.H.264.DUAL-Lucano22/GNOSIA.S01E01.Starting.Point.1080p.CR.WEB-DL.AAC2.0.H.264.DUAL-Lucano22.mkv",
    "/media/SSD/Animes/Guin.Saga.S01.1080p.Bluray.FLAC.2.0.10bit.x265-gc7/Guin.Saga.S01E01.1080p.Bluray.FLAC.2.0.10bit.x265-gc7.mkv",
    "/media/SSD/Animes/[Erai-raws] Ashita no Joe - 01 ~ 79 [1080p CR WEB-DL AVC EAC3][MultiSub]/[Erai-raws] Ashita no Joe - 01 [1080p CR WEB-DL AVC EAC3][MultiSub][8C73B561].mkv",
];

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

/// Extracts the first 200 subtitle packets of every available episode, header included, so the
/// mutated text keeps the section layout that a real script has. Runs once; later campaigns
/// reuse `target/ass-corpus/`.
fn extract_real_scripts(dir: &Path) {
    if dir.join(".complete").is_file() {
        return;
    }
    if fs::create_dir_all(dir).is_err() {
        return;
    }
    let mut extracted = false;
    for (number, path) in EPISODES.iter().enumerate() {
        let path = Path::new(path);
        if !path.is_file() {
            continue;
        }
        let Ok(mut demuxer) = MkvDemuxer::open(path) else {
            continue;
        };
        let Some(stream) = demuxer
            .streams()
            .iter()
            .find(|stream| stream.kind == StreamKind::Subtitle && stream.codec == Codec::Ass)
            .cloned()
        else {
            continue;
        };
        let mut text = String::from_utf8_lossy(&stream.extradata).into_owned();
        text.push_str("\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n");
        let mut packets = 0;
        while packets < 200 {
            match demuxer.read_packet() {
                Ok(Some(packet)) if packet.stream == stream.index => {
                    text.push_str(&String::from_utf8_lossy(&packet.data));
                    text.push('\n');
                    packets += 1;
                }
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => break,
            }
        }
        if packets > 0 {
            let name = format!("episode-{number}.ass");
            if fs::write(dir.join(name), text).is_err() {
                return;
            }
            extracted = true;
        }
    }
    // A missing `/media/SSD` must not cache an empty corpus forever.
    if extracted {
        let _ = fs::write(dir.join(".complete"), b"");
    }
}

fn corpus(include_real: bool) -> Vec<Vec<u8>> {
    if !include_real {
        return vec![include_bytes!("fixtures/sample.ass").to_vec(), Vec::new()];
    }
    let root = workspace();
    if include_real {
        extract_real_scripts(&root.join("target/ass-corpus"));
    }
    let mut paths = Vec::new();
    for dir in [
        root.join("test-data"),
        root.join("crates/rpv-ass/tests/fixtures"),
        root.join("target/ass-corpus"),
    ] {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("ass"))
            {
                paths.push(path);
            }
        }
    }
    paths.sort();
    let mut corpus: Vec<Vec<u8>> = paths
        .iter()
        .filter_map(|path| fs::read(path).ok())
        .collect();
    // The empty input is mandatory and always present.
    corpus.push(Vec::new());
    assert!(!corpus.is_empty());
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
        // Arbitrary payloads keep the parser honest when no seed byte exists.
        let len = (next(state) % 256) as usize;
        return (0..len).map(|_| next(state) as u8).collect();
    }
    let mut data = base.to_vec();
    match next(state) % 16 {
        // One to sixteen bit flips.
        0..=5 => {
            for _ in 0..1 + next(state) % 16 {
                let at = (next(state) as usize) % data.len();
                data[at] ^= next(state) as u8;
            }
        }
        // Truncation.
        6 | 7 => {
            let len = (next(state) as usize) % data.len();
            data.truncate(len);
        }
        // A deleted slice.
        8 => {
            let start = (next(state) as usize) % data.len();
            let len = 1 + (next(state) as usize) % (data.len() - start);
            data.drain(start..start + len);
        }
        // A duplicated slice, the mutation that grows tag nesting.
        9 | 10 => {
            let start = (next(state) as usize) % data.len();
            let len = 1 + (next(state) as usize) % (data.len() - start).min(64);
            let slice = data[start..start + len].to_vec();
            let reps = 1 + (next(state) as usize) % 8;
            let at = (next(state) as usize) % (data.len() + 1);
            data = insert(&data, at, &slice, reps);
        }
        // The structural case: repeat a short slice thousands of times.
        11 => {
            let start = (next(state) as usize) % data.len();
            let len = 1 + (next(state) as usize) % (data.len() - start).min(8);
            let slice = data[start..start + len].to_vec();
            let reps = 1 + (next(state) as usize) % 65_536;
            let at = (next(state) as usize) % (data.len() + 1);
            data = insert(&data, at, &slice, reps);
        }
        // A run of one byte.
        12 => {
            let start = (next(state) as usize) % data.len();
            let len = 1 + (next(state) as usize) % (data.len() - start);
            let byte = next(state) as u8;
            data[start..start + len].fill(byte);
        }
        // Fully random payload, sometimes empty.
        13 | 14 => {
            let len = (next(state) as usize) % 4096;
            data = (0..len).map(|_| next(state) as u8).collect();
        }
        // Combined flip and truncation.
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

/// Runs the parser over one input and checks the allocations stay proportional to the text.
fn exercise(data: &[u8]) {
    let text = String::from_utf8_lossy(data);
    let script = parse_script(&text);
    let spans: usize = script.events.iter().map(|event| event.spans.len()).sum();
    assert!(
        spans <= text.len() + 1,
        "{} spans from {} bytes",
        spans,
        text.len()
    );
    for font in &script.fonts {
        assert!(font.data.len() <= text.len());
    }
    for graphic in &script.graphics {
        assert!(graphic.data.len() <= text.len());
    }
    let mut end = text.len().min(2048);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let _ = parse_text(&text[..end]);
    for event in &script.events {
        let _ = event.duration_cs();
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
                        "ASS fuzz: one input did not finish in {:?}; wrote {} bytes to {}",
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
    let dump = workspace().join("target/ass-fuzz-last-input.ass");
    let watchdog = Watchdog::start(dump.clone(), PER_INPUT_LIMIT);
    let mut state = SEED;
    let started = Instant::now();
    let mut count = 0u64;
    let mut largest = 0usize;
    while started.elapsed() < Duration::from_secs(seconds) {
        let base = &corpus[(next(&mut state) as usize) % corpus.len()];
        let data = Arc::new(mutate(base, &mut state));
        largest = largest.max(data.len());
        watchdog.begin(&data);
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| exercise(data.as_slice())));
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
#[ignore = "600-second deterministic ASS mutation campaign"]
fn mutation_campaign() {
    campaign(seconds(600), true);
}

#[test]
fn unclosed_braces_are_linear() {
    // Every `{` used to search the whole tail for a `}` that does not exist, which is quadratic.
    let text = "{".repeat(1_000_000);
    let started = Instant::now();
    let spans = parse_text(&text);
    assert_eq!(spans.len(), 1);
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn nested_transforms_are_bounded() {
    // `{\t(\t(...\b1}` used to recurse once per level and overflow the stack.
    let text = format!("{{{}\\b1}}", "\\t(".repeat(100_000));
    let spans = parse_text(&text);
    assert_eq!(spans.len(), 1);
}
