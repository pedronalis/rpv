mod common;
use rpv_core::{Packet, VideoDecoder};
use rpv_vp8::Decoder;
use std::time::{Duration, Instant};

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

fn run(seconds: u64, loaded: Vec<Vec<(Vec<u8>, i64)>>) {
    assert!(seconds > 0 && !loaded.is_empty() && loaded.iter().all(|f| !f.is_empty()));
    println!("seed 0x5eed1234abcd0001, {} sources", loaded.len());
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut rng = Rng(0x5eed_1234_abcd_0001);
    let mut iterations = 0u64;
    while Instant::now() < deadline {
        let file = rng.below(loaded.len());
        let frames = &loaded[file];
        let count = 1 + rng.below(frames.len().min(8));
        let mutation_rounds = 1 + rng.below(6);
        let mut packets: Vec<Packet> = Vec::with_capacity(count);
        for (i, (data, ts)) in frames.iter().take(count).enumerate() {
            let mut bytes = data.clone();
            if i > 0 || rng.below(2) == 0 {
                for _ in 0..mutation_rounds {
                    if bytes.is_empty() {
                        break;
                    }
                    let at = rng.below(bytes.len());
                    bytes[at] ^= (rng.next() & 0xff) as u8;
                }
            }
            packets.push(Packet {
                stream: 0,
                pts: Some(*ts / 1000),
                dts: None,
                duration: None,
                keyframe: i == 0,
                data: bytes,
            });
        }
        let mut dec = Decoder::new();
        for packet in &packets {
            let _ = dec.send(packet);
            while VideoDecoder::receive(&mut dec).unwrap().is_some() {}
        }
        iterations += 1;
    }
    println!("{iterations} mutacoes sem panico em {seconds}s");
}

#[test]
fn mutation_smoke() {
    run(2, vec![common::ivf_frames(include_bytes!("data/tiny.ivf"))]);
}

#[test]
#[ignore = "10 minute mutation fuzz; RPV_FUZZ_SECS=600"]
fn mutation_fuzz() {
    let seconds = std::env::var("RPV_FUZZ_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(600);
    let loaded = common::vectors()
        .iter()
        .map(|p| common::ivf_frames(&std::fs::read(p).unwrap()))
        .collect();
    run(seconds, loaded);
}
