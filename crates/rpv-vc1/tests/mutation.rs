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

struct SimpleInput {
    extradata: Vec<u8>,
    packets: Vec<Vec<u8>>,
    mbw: usize,
    mbh: usize,
}

fn read_rcv(data: &[u8]) -> Option<SimpleInput> {
    if data.len() < 24 || data[3] != 0xc5 {
        return None;
    }
    let size = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
    if size < 4 {
        return None;
    }
    let extradata = data[8..12].to_vec();
    let mut offset = 8 + size;
    let height = u32::from_le_bytes([
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
    ]) as usize;
    let width = u32::from_le_bytes([
        data[offset + 4],
        data[offset + 5],
        data[offset + 6],
        data[offset + 7],
    ]) as usize;
    offset += 12 + 8 + 4;
    let mut packets = Vec::new();
    while offset + 8 <= data.len() {
        let frame_size = data[offset] as usize
            | (data[offset + 1] as usize) << 8
            | (data[offset + 2] as usize) << 16;
        offset += 8;
        if frame_size == 0 || offset + frame_size > data.len() {
            break;
        }
        packets.push(data[offset..offset + frame_size].to_vec());
        offset += frame_size;
    }
    Some(SimpleInput {
        extradata,
        packets,
        mbw: width.div_ceil(16),
        mbh: height.div_ceil(16),
    })
}

fn fuzz_for(seconds: u64) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/fate/vc1");
    let mut rng = Rng(SEED);
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut advanced = Vec::new();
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
        let frames: Vec<Vec<u8>> = split_start_codes(&data)
            .into_iter()
            .filter(|(code, _)| *code == 0x0d)
            .map(|(_, payload)| payload.to_vec())
            .collect();
        assert!(!frames.is_empty(), "{name} has no frame headers");
        advanced.push((sequence.to_vec(), entry.to_vec(), frames));
    }
    let mut simple = Vec::new();
    for name in ["SMM0005.rcv", "SMM0015.rcv"] {
        let path = root.join(name);
        assert!(path.exists(), "missing FATE vector {}", path.display());
        let data = std::fs::read(&path).expect("read vector");
        let input = read_rcv(&data).expect("vc1test container");
        assert!(!input.packets.is_empty(), "{name} has no packets");
        simple.push(input);
    }

    let mut iterations = 0u64;
    while Instant::now() < deadline {
        let (sequence, entry, frames) = &advanced[rng.below(advanced.len())];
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
            let frame = &frames[rng.below(frames.len())];
            let mut mutated_frame = frame[..frame.len().min(8)].to_vec();
            if let Some(byte) = mutated_frame.first_mut() {
                *byte ^= 1 << rng.below(8);
            }
            let _ = parse_frame_header(&mutated_frame, &header);
        }

        let input = &simple[rng.below(simple.len())];
        let mut mutated_extra = input.extradata.clone();
        for _ in 0..rng.below(3) + 1 {
            let at = rng.below(mutated_extra.len());
            mutated_extra[at] ^= 1 << rng.below(8);
        }
        let _ = rpv_vc1::simple::parse_sequence_header(&mutated_extra);
        if let Ok(sequence) = rpv_vc1::simple::parse_sequence_header(&input.extradata) {
            let packet = &input.packets[rng.below(input.packets.len())];
            let mut mutated_packet = packet[..packet.len().min(16)].to_vec();
            if let Some(byte) = mutated_packet.first_mut() {
                *byte ^= 1 << rng.below(8);
            }
            let _ = rpv_vc1::simple::parse_frame_header(
                &mutated_packet,
                &sequence,
                input.mbw,
                input.mbh,
            );
        }
        iterations += 1;
    }
    assert!(iterations > 0);
    println!("vc1 fuzz: {iterations} mutations in {seconds}s, seed {SEED:#x} (advanced + simple)");
}

#[test]
#[ignore = "external FATE VC-1/WMV3 corpus; see docs/testing-external-corpora.md"]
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
