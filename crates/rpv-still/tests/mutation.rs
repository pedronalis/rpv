//! Mutation fuzzing of the JPEG, PNG and DEFLATE decoders: bit flips, byte overwrites,
//! truncation, insertion, duplicated runs, and forged dimensions. Every case runs under
//! `catch_unwind` with a counting allocator; a panic, or a peak allocation out of proportion
//! to the input, saves the input to `target/still-fuzz-last-input.bin` and fails. Inflate is
//! also checked against miniz_oxide: whatever it decodes, ours must decode identically.
//!
//! The normal suite runs a two-second smoke campaign per decoder; the long one is opt-in:
//!
//! ```text
//! RPV_FUZZ_SECS=200 python3 scripts/cpu-proof-guard.py --heavy -- \
//!     cargo test -j 4 --release -p rpv-still --test mutation campaign -- --ignored --nocapture
//! ```
use rpv_still::{Limits, inflate};
use std::alloc::{GlobalAlloc, Layout, System};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

struct Counting;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let live = LIVE.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
        PEAK.fetch_max(live, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        if size > layout.size() {
            let live =
                LIVE.fetch_add(size - layout.size(), Ordering::Relaxed) + size - layout.size();
            PEAK.fetch_max(live, Ordering::Relaxed);
        } else {
            LIVE.fetch_sub(layout.size() - size, Ordering::Relaxed);
        }
        unsafe { System.realloc(ptr, layout, size) }
    }
}
#[global_allocator]
static ALLOCATOR: Counting = Counting;
/// Allocation peaks are only meaningful one decode at a time.
static SERIAL: Mutex<()> = Mutex::new(());

/// Largest peak allocation allowed per input byte (plus `SLACK`). A one-bit-per-pixel PNG
/// at DEFLATE's 1032:1 limit expands about 33,000 times into RGBA; JPEG stays near 3,000.
const PER_BYTE: usize = 40_000;
const SLACK: usize = 16 << 20;

/// "RPVSTILL".
const SEED: u64 = 0x5250_5653_5449_4c4c;

fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

fn corpus(extension: &str) -> Vec<Vec<u8>> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    let mut paths: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == extension))
        .collect();
    paths.sort();
    paths.iter().map(|p| std::fs::read(p).unwrap()).collect()
}

fn mutate(data: &mut Vec<u8>, state: &mut u64) {
    for _ in 0..=next(state) % 6 {
        if data.is_empty() {
            data.push(next(state) as u8);
        }
        let at = next(state) as usize % data.len();
        match next(state) % 7 {
            0 => data[at] ^= 1 << (next(state) % 8),
            1 => data[at] = next(state) as u8,
            2 => data.truncate(at.max(1)),
            3 => data.insert(at, next(state) as u8),
            4 => {
                let end = (at + 1 + next(state) as usize % 16).min(data.len());
                let run = data[at..end].to_vec();
                data.splice(at..at, run);
            }
            // Forged sizes: overwrite a 16-bit field with a large value.
            5 if at + 2 <= data.len() => {
                data[at..at + 2].copy_from_slice(&(0x4000u16 | next(state) as u16).to_be_bytes())
            }
            _ => data[at] = [0x00, 0xff, 0xd8, 0xda, 0xc4, 0xdd][next(state) as usize % 6],
        }
    }
}

fn save_and_fail(data: &[u8], why: &str) -> ! {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/still-fuzz-last-input.bin");
    let _ = std::fs::write(&path, data);
    panic!("{why}; input saved to {}", path.display());
}

/// Runs `decode` on `data` under the panic and allocation checks.
fn checked<T>(data: &[u8], decode: impl FnOnce(&[u8]) -> T) -> T {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let before = LIVE.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    let result = catch_unwind(AssertUnwindSafe(|| decode(data)));
    let peak = PEAK.load(Ordering::Relaxed).saturating_sub(before);
    match result {
        Ok(value) if peak <= PER_BYTE * data.len() + SLACK => value,
        Ok(_) => save_and_fail(
            data,
            &format!("peak allocation {peak} for {} bytes", data.len()),
        ),
        Err(_) => save_and_fail(data, "panic"),
    }
}

fn pictures(extension: &str, duration: Duration) {
    let corpus = corpus(extension);
    let limits = Limits::default();
    let mut state = SEED ^ extension.len() as u64;
    let (start, mut runs, mut decoded) = (Instant::now(), 0u64, 0u64);
    while start.elapsed() < duration {
        let mut data = corpus[next(&mut state) as usize % corpus.len()].clone();
        mutate(&mut data, &mut state);
        if checked(&data, |d| rpv_still::decode(d, &limits).is_ok()) {
            decoded += 1;
        }
        runs += 1;
    }
    println!("{extension}: {runs} mutated pictures, {decoded} still decoded");
    assert!(runs > 100, "{runs}");
}

fn deflate(duration: Duration) {
    let mut state = SEED;
    let (start, mut runs, mut agreed) = (Instant::now(), 0u64, 0u64);
    while start.elapsed() < duration {
        // A source with runs and noise, so streams mix literals, matches and all block types.
        let length = next(&mut state) as usize % 3000;
        let source: Vec<u8> = (0..length)
            .map(|i| {
                if next(&mut state).is_multiple_of(4) {
                    next(&mut state) as u8
                } else {
                    (i / 7) as u8
                }
            })
            .collect();
        let level = (next(&mut state) % 11) as u8;
        let mut stream = miniz_oxide::deflate::compress_to_vec(&source, level);
        if runs % 2 == 1 {
            mutate(&mut stream, &mut state);
        }
        let mut ours = Vec::new();
        let result = checked(&stream, |d| inflate::inflate(d, &mut ours, 1 << 20));
        let reference = miniz_oxide::inflate::decompress_to_vec_with_limit(&stream, 1 << 20);
        if let Ok(expected) = reference {
            if result.is_err() || ours != expected {
                save_and_fail(&stream, "inflate disagrees with miniz_oxide");
            }
            agreed += 1;
        }
        if runs % 2 == 0 && ours != source {
            save_and_fail(&stream, "valid stream decoded wrongly");
        }
        runs += 1;
    }
    println!("deflate: {runs} streams, {agreed} decoded by miniz_oxide and identical here");
    assert!(runs > 10, "{runs}");
}

fn seconds() -> Duration {
    Duration::from_secs(
        std::env::var("RPV_FUZZ_SECS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(600),
    )
}

#[test]
fn smoke_jpeg() {
    pictures("jpg", Duration::from_secs(2));
}

#[test]
fn smoke_png() {
    pictures("png", Duration::from_secs(2));
}

#[test]
fn smoke_deflate() {
    deflate(Duration::from_secs(2));
}

#[test]
#[ignore]
fn campaign_jpeg() {
    pictures("jpg", seconds());
}

#[test]
#[ignore]
fn campaign_png() {
    pictures("png", seconds());
}

#[test]
#[ignore]
fn campaign_deflate() {
    deflate(seconds());
}

#[test]
fn forged_sizes_are_refused_before_allocating() {
    // A JPEG frame header claiming 16384x4096 with almost no data behind it.
    let mut jpeg = vec![0xff, 0xd8, 0xff, 0xc0, 0, 17, 8, 0x10, 0, 0x40, 0];
    jpeg.extend_from_slice(&[3, 1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0, 0xff, 0xd9]);
    let error = checked(&jpeg, |d| rpv_still::decode(d, &Limits::default()).err());
    assert!(error.is_some());
    // A PNG header claiming 16384x4096 RGBA with a 20-byte image stream.
    let mut png =
        b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR\0\0\x40\0\0\0\x10\0\x08\x06\0\0\0\0\0\0\0".to_vec();
    let idat = miniz_oxide::deflate::compress_to_vec_zlib(&[0; 64], 9);
    png.extend_from_slice(&(idat.len() as u32).to_be_bytes());
    png.extend_from_slice(b"IDAT");
    png.extend_from_slice(&idat);
    png.extend_from_slice(&[0; 4]);
    let error = checked(&png, |d| rpv_still::decode(d, &Limits::default()).err());
    assert!(error.is_some());
}
