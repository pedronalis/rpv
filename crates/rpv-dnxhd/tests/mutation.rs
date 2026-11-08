mod support;

use std::path::Path;
use std::time::{Duration, Instant};

use rpv_core::{Packet, VideoDecoder};

/// Registered fuzz seed: ASCII "DNXHD" plus stream 1.
const SEED: u64 = 0x444e_5848_4430_0001;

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
    for name in [
        "dnxhd-10bit.mov",
        "dnxhr-lb.mov",
        "dnxhr-sq.mov",
        "dnxhr-hq.mov",
        "dnxhr-hqx.mov",
        "dnxhr-444.mov",
        "dnxhr-444-gbr.mov",
        "interlaced-tff.mov",
        "interlaced-bff.mov",
    ] {
        for packet in support::decode_packets(&fixture(name)) {
            packets.push(packet.data);
        }
    }
    // The external FATE corpus, when it is present, adds the MBAFF and 4K
    // DNxHR forms; the test still runs on a clean checkout without it.
    let fate = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/fate/dnxhd");
    if let Ok(entries) = std::fs::read_dir(fate) {
        for path in entries.filter_map(|entry| entry.ok().map(|entry| entry.path())) {
            for packet in support::decode_packets(&path) {
                packets.push(packet.data);
            }
        }
    }
    assert!(!packets.is_empty(), "no DNxHD fuzz seed packets");
    packets
}

fn mutate(data: &mut Vec<u8>, state: &mut u64) {
    match next(state) % 7 {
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
            if data.len() > 0x30 {
                let at = [0x18, 0x1a, 0x16c, 0x16e][(next(state) % 4) as usize];
                if at + 1 < data.len() {
                    data[at] = next(state) as u8;
                    data[at + 1] = next(state) as u8;
                }
            }
        }
        5 => {
            if data.len() > 0x2c {
                data[0x28..0x2c].copy_from_slice(&(next(state) as u32).to_be_bytes());
            }
        }
        _ => {
            if !data.is_empty() {
                let at = next(state) as usize % data.len();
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
    let mut decoder = rpv_dnxhd::Decoder::new();
    let mut count = 0u64;
    let mut produced = 0u64;
    while Instant::now() < deadline {
        count += 1;
        let mut data = if next(&mut state).is_multiple_of(6) {
            let len = 0x280 + (next(&mut state) as usize % 4096);
            let mut random = vec![0u8; len];
            for byte in &mut random {
                *byte = next(&mut state) as u8;
            }
            random[0..4].copy_from_slice(&0x0000_0280u32.to_be_bytes());
            random[4] = 0x01;
            random[5] = 0x01;
            random[0x21] = 0x20;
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
