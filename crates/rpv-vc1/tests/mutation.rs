//! Mutation fuzzing of the VC-1 header parser with a fixed seed.

use std::path::Path;
use std::time::{Duration, Instant};

use rpv_vc1::{
    find_start_code, parse_entry_point, parse_frame_header, parse_sequence_header,
    split_start_codes,
};

const SEED: u64 = 0x2545_f491_4f6c_dd1d;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn fuzz_for(seconds: u64) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/fate/vc1");
    let mut rng = Rng(SEED);
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut iterations = 0u64;
    for name in [
        "SA00040.vc1",
        "SA00050.vc1",
        "SA10091.vc1",
        "SA20021.vc1",
        "ilaced_twomv.vc1",
    ] {
        let path = root.join(name);
        assert!(path.exists(), "missing FATE vector {}", path.display());
        let data = std::fs::read(&path).expect("read vector");
        let sequence = find_start_code(&data, 0x0f).expect("sequence header");
        let entry = find_start_code(&data, 0x0e).expect("entry point");
        let frames: Vec<&[u8]> = split_start_codes(&data)
            .into_iter()
            .filter(|(code, _)| *code == 0x0d)
            .map(|(_, payload)| payload)
            .collect();
        assert!(!frames.is_empty(), "{name} has no frame headers");
        while Instant::now() < deadline {
            let mut mutated = sequence[..sequence.len().min(24)].to_vec();
            for _ in 0..rng.below(4) + 1 {
                let at = rng.below(mutated.len());
                mutated[at] ^= 1 << rng.below(8);
            }
            let _ = parse_sequence_header(&mutated);
            let mut mutated_entry = entry[..entry.len().min(16)].to_vec();
            for _ in 0..rng.below(4) + 1 {
                let at = rng.below(mutated_entry.len());
                mutated_entry[at] ^= 1 << rng.below(8);
            }
            if let Ok(header) = parse_sequence_header(sequence) {
                let _ = parse_entry_point(&mutated_entry, &header);
                let frame = frames[rng.below(frames.len())];
                let mut mutated_frame = frame[..frame.len().min(8)].to_vec();
                if let Some(byte) = mutated_frame.first_mut() {
                    *byte ^= 1 << rng.below(8);
                }
                let _ = parse_frame_header(&mutated_frame, &header);
            }
            iterations += 1;
        }
    }
    assert!(iterations > 0);
    println!("vc1 header fuzz: {iterations} mutations in {seconds}s, seed {SEED:#x}");
}

#[test]
fn mutation_smoke() {
    fuzz_for(3);
}

#[test]
#[ignore = "long mutation run; set RPV_FUZZ_SECS=600 for the task proof"]
fn mutation_600s() {
    let seconds = std::env::var("RPV_FUZZ_SECS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(600);
    fuzz_for(seconds);
}
