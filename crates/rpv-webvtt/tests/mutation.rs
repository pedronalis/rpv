//! Deterministic mutation campaign for the WebVTT file, cue text and Matroska cue parsers.
//!
//! The corpus is every `target/fate/sub/WebVTT*.vtt` sample plus built-in files that exercise the
//! header, regions, every setting and every text tag. Mutations are byte-level: flips, truncation,
//! slice deletion/duplication, structural runs and random payloads. A watchdog writes the input
//! that hangs to `target/webvtt-fuzz-last-input` and exits non-zero.
//!
//! Smoke run: `cargo test -p rpv-webvtt --test mutation`. The 600-second campaign is opt-in:
//!
//! ```text
//! RPV_FUZZ_SECS=600 nice -n 19 cargo test -j 4 -p rpv-webvtt --release \
//!     --test mutation mutation_campaign -- --ignored --nocapture
//! ```

use rpv_webvtt::{parse_bytes, parse_codec_private, parse_cue_text, parse_mkv_cue};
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

/// "RPVWVTT1".
const SEED: u64 = 0x5250_5657_5654_5431;
const PER_INPUT_LIMIT: Duration = Duration::from_secs(5);
const MAX_INPUT: usize = 1 << 20;

const SEEDS: [&str; 2] = [
    "WEBVTT - seed\nKind: captions\nX-TIMESTAMP-MAP=LOCAL:00:00.000,MPEGTS:0\n\n\
     NOTE note\nover two lines\n\n\
     STYLE\n::cue(b) { color: red }\n\n\
     REGION\nid:r width:40% lines:3 regionanchor:0%,100% viewportanchor:10%,90% scroll:up\n\n\
     id one\n00:00:01.000 --> 00:02.500 vertical:rl line:-1,end position:20%,line-left size:60% align:start region:r\n\
     <c.red.big><v.loud Roger>hi <b>bold <i>both</i></b></v></c> <lang ja><ruby>愛<rt>あい</rt></ruby></lang>\
     <00:01.500>&amp;&lt;&gt;&nbsp;&lrm;&rlm;&#233;&#x1F600;\nsecond line\n\n\
     00:03.000 --> 00:04.000\n&unknown; &#xZZ; <unclosed\n",
    "WEBVTT\n\n00:00.000 --> 00:00.001\n",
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
    std::env::var("RPV_FUZZ_SECS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn corpus(include_external: bool) -> Vec<Vec<u8>> {
    if !include_external {
        return SEEDS
            .iter()
            .map(|seed| seed.as_bytes().to_vec())
            .chain(std::iter::once(Vec::new()))
            .collect();
    }
    let mut corpus: Vec<Vec<u8>> = SEEDS.iter().map(|seed| seed.as_bytes().to_vec()).collect();
    let dir = workspace().join("target/fate/sub");
    if let Ok(entries) = fs::read_dir(dir) {
        let mut paths: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("vtt"))
                    && path
                        .file_name()
                        .is_some_and(|name| name.to_string_lossy().starts_with("WebVTT"))
            })
            .collect();
        paths.sort();
        for path in paths {
            if let Ok(bytes) = fs::read(path) {
                corpus.push(bytes);
            }
        }
    }
    corpus.push(Vec::new());
    corpus
}

fn insert(data: &[u8], at: usize, slice: &[u8], reps: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len().saturating_add(slice.len().saturating_mul(reps)));
    out.extend_from_slice(&data[..at]);
    for _ in 0..reps {
        out.extend_from_slice(slice);
    }
    out.extend_from_slice(&data[at..]);
    out
}

fn mutate(base: &[u8], state: &mut u64) -> Vec<u8> {
    if base.is_empty() {
        let len = (next(state) % 512) as usize;
        return (0..len).map(|_| next(state) as u8).collect();
    }
    let mut data = base.to_vec();
    match next(state) % 16 {
        0..=5 => {
            for _ in 0..1 + next(state) % 16 {
                let at = (next(state) as usize) % data.len();
                data[at] ^= next(state) as u8;
            }
        }
        6 | 7 => {
            let len = (next(state) as usize) % data.len();
            data.truncate(len);
        }
        8 => {
            let start = (next(state) as usize) % data.len();
            let len = 1 + (next(state) as usize) % (data.len() - start);
            data.drain(start..start + len);
        }
        9 | 10 => {
            let start = (next(state) as usize) % data.len();
            let len = 1 + (next(state) as usize) % (data.len() - start).min(64);
            let slice = data[start..start + len].to_vec();
            let reps = 1 + (next(state) as usize) % 8;
            let at = (next(state) as usize) % (data.len() + 1);
            data = insert(&data, at, &slice, reps);
        }
        11 => {
            let start = (next(state) as usize) % data.len();
            let len = 1 + (next(state) as usize) % (data.len() - start).min(8);
            let slice = data[start..start + len].to_vec();
            let reps = 1 + (next(state) as usize) % 65_536;
            let at = (next(state) as usize) % (data.len() + 1);
            data = insert(&data, at, &slice, reps);
        }
        12 => {
            let start = (next(state) as usize) % data.len();
            let len = 1 + (next(state) as usize) % (data.len() - start);
            let byte = next(state) as u8;
            data[start..start + len].fill(byte);
        }
        13 | 14 => {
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

fn exercise(data: &[u8]) {
    let document = parse_bytes(data);
    if let Ok(document) = document {
        for cue in &document.cues {
            let _ = cue.plain_text();
            let _ = cue.chapter_text();
        }
        assert!(document.cues.len() <= data.len() + 1);
    }
    let text = String::from_utf8_lossy(data);
    let nodes = parse_cue_text(&text);
    assert!(nodes.len() <= data.len() + 1);
    let _ = parse_mkv_cue(data, Some(data), &[], 0, u64::MAX / 2);
    let _ = parse_codec_private(data);
    // A missing or mutated signature must exercise the tolerant path too.
    let mut with_header = b"WEBVTT\n\n".to_vec();
    with_header.extend_from_slice(data);
    with_header.truncate(MAX_INPUT);
    let _ = parse_bytes(&with_header);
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
                        "WebVTT fuzz: one input did not finish in {limit:?}; wrote {} bytes to {}",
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
    let dump = workspace().join("target/webvtt-fuzz-last-input");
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
#[ignore = "600-second deterministic WebVTT mutation campaign"]
fn mutation_campaign() {
    campaign(seconds(600), true);
}

#[test]
fn long_tag_and_entity_runs_are_linear() {
    let input = "<".repeat(1_000_000);
    let started = Instant::now();
    let nodes = parse_cue_text(&input);
    assert!(nodes.len() <= 2);
    assert!(started.elapsed() < Duration::from_secs(5));

    let input = "<b>".repeat(100_000);
    let started = Instant::now();
    let nodes = parse_cue_text(&input);
    assert_eq!(nodes.len(), 1);
    assert!(started.elapsed() < Duration::from_secs(5));

    let input = "&amp;".repeat(200_000);
    let started = Instant::now();
    let nodes = parse_cue_text(&input);
    let text: String = nodes.iter().map(|node| node.plain_text()).collect();
    assert_eq!(text.len(), 200_000);
    assert!(started.elapsed() < Duration::from_secs(5));
}
