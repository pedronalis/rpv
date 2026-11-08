mod support;

use std::path::Path;
use std::time::{Duration, Instant};

use rpv_core::{Packet, VideoDecoder};

/// Registered fuzz seed: ASCII "PRORES" plus stream 1.
const SEED: u64 = 0x5052_4f52_4553_3001;

fn next(state: &mut u64) -> u64 {
    let mut value = *state;
    value ^= value << 13;
    value ^= value >> 7;
    value ^= value << 17;
    *state = value;
    value
}

fn fixture(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

fn corpus() -> Vec<Vec<u8>> {
    let mut packets = Vec::new();
    for name in ["prores-422.mov", "prores-4444.mov"] {
        for packet in support::decode_packets(&fixture(name)) {
            packets.push(packet.data);
        }
    }
    assert!(!packets.is_empty(), "no ProRes fuzz seed packets");
    packets
}

fn mutate(data: &mut Vec<u8>, state: &mut u64) {
    match next(state) % 6 {
        0 => {
            let flips = 1 + next(state) % 8;
            for _ in 0..flips {
                if data.is_empty() {
                    break;
                }
                let at = next(state) as usize % data.len();
                data[at] ^= 1 << (next(state) % 8);
            }
        }
        1 => {
            let len = next(state) as usize % (data.len().max(1) + 1);
            data.truncate(len);
        }
        2 => {
            let extra = next(state) as usize % 64;
            for _ in 0..extra {
                data.push(next(state) as u8);
            }
        }
        3 => {
            if !data.is_empty() {
                let at = next(state) as usize % data.len();
                let len = (next(state) as usize % 32).min(data.len() - at);
                data[at..at + len].fill(0xff);
            }
        }
        4 => {
            if data.len() > 20 {
                // Exercise the dimension and slice-count caps.
                let at = 8 + (next(state) as usize % 8);
                data[at] = next(state) as u8;
            }
        }
        _ => {
            if data.len() > 8 {
                let at = 8 + (next(state) as usize % (data.len() - 8));
                data[at] = 0;
            }
        }
    }
}

#[test]
fn mutated_packets_never_panic_or_allocate_unbounded() {
    let seconds = std::env::var("RPV_FUZZ_SECS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(2u64);
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let seeds = corpus();
    let mut state = SEED;
    let mut decoder = rpv_prores::Decoder::new();
    let mut count = 0u64;
    let mut produced = 0u64;
    while Instant::now() < deadline {
        count += 1;
        let mut data = if next(&mut state).is_multiple_of(5) {
            let len = 28 + (next(&mut state) as usize % 2048);
            let mut random = vec![0u8; len];
            for byte in &mut random {
                *byte = next(&mut state) as u8;
            }
            random[4..8].copy_from_slice(b"icpf");
            random[8..10].copy_from_slice(&20u16.to_be_bytes());
            random[16..18].copy_from_slice(&64u16.to_be_bytes());
            random[18..20].copy_from_slice(&48u16.to_be_bytes());
            random
        } else {
            seeds[next(&mut state) as usize % seeds.len()].clone()
        };
        mutate(&mut data, &mut state);
        let packet = Packet {
            stream: 0,
            pts: Some(count as i64),
            dts: Some(count as i64),
            duration: None,
            keyframe: true,
            data,
        };
        if let Err(error) = decoder.send(&packet) {
            let message = format!("{error:?}");
            assert!(
                !message.contains("panicked"),
                "worker panic after {count} mutations: {message}"
            );
        }
        while let Some(_frame) = decoder.receive().expect("receive") {
            produced += 1;
        }
    }
    println!("seed=0x{SEED:016x} mutations={count} frames={produced}");
}
