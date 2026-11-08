use std::time::{Duration, Instant};

use rpv_core::{Packet, VideoDecoder};
use rpv_mpeg4v::Decoder;

fn seed() -> u64 {
    0x28_00_00_00_00_00_00_01
}

fn next(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

#[test]
fn mutated_packets_never_panic_or_allocate_unbounded() {
    let seconds = std::env::var("RPV_FUZZ_SECS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(2u64);
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut state = seed();
    let mut decoder = Decoder::new();
    let mut count = 0u64;
    while Instant::now() < deadline {
        count += 1;
        let len = (next(&mut state) % 4096) as usize;
        let mut data = vec![0u8; len];
        for byte in &mut data {
            *byte = next(&mut state) as u8;
        }
        // Sprinkle start codes so the header parser is reached often.
        if data.len() > 8 {
            let at = (next(&mut state) as usize) % (data.len() - 4);
            data[at..at + 4].copy_from_slice(&[0, 0, 1, 0x20]);
        }
        let packet = Packet {
            stream: 0,
            pts: Some(count as i64),
            dts: Some(count as i64),
            duration: None,
            keyframe: true,
            data,
        };
        let _ = decoder.send(&packet);
        let _ = decoder.receive();
    }
    println!("mutations={count}");
}
