use rpv_core::{Packet, VideoDecoder};
use rpv_mpeg2v::Decoder;

fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

#[test]
fn mutation_does_not_panic() {
    let seed = 0x5250_5632_4d50_4532u64;
    let fixture = std::fs::read("tests/data/syn.m2v").unwrap();
    let seconds: u64 = std::env::var("RPV_FUZZ_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(seconds);
    let mut state = seed;
    let mut cases = 0u64;
    while std::time::Instant::now() < deadline {
        let mut data = fixture.clone();
        let flips = 1 + (next(&mut state) % 12) as usize;
        for _ in 0..flips {
            let at = (next(&mut state) as usize) % data.len();
            data[at] ^= 1 << (next(&mut state) & 7);
        }
        let cut = if next(&mut state) & 3 == 0 {
            (next(&mut state) as usize) % data.len()
        } else {
            data.len()
        };
        let mut decoder = Decoder::new();
        let packet = Packet {
            stream: 0,
            pts: Some(0),
            dts: Some(0),
            duration: None,
            keyframe: true,
            data: data[..cut].to_vec(),
        };
        let _ = decoder.send(&packet);
        let _ = decoder.drain();
        while let Ok(Some(_)) = decoder.receive() {}
        cases += 1;
    }
    println!("seed {seed:#x}: {cases} mutations, {seconds}s, no panic");
}
