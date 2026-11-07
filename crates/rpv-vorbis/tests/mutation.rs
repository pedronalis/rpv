//! Mutation fuzzing for the Vorbis decoder with a fixed, registered seed.
//!
//! The normal suite runs a few seconds. The proof run uses `RPV_FUZZ_SECS=600`:
//!
//! ```text
//! RPV_FUZZ_SECS=600 nice -n 19 cargo test -j 4 -p rpv-vorbis --test mutation -- --nocapture
//! ```
//!
//! It starts from the committed Ogg fixture, mutates the three setup headers (the most
//! allocation- and recursion-heavy parsing path) and audio packets, and requires that no input
//! can panic the decoder. Decoder errors are expected and simply end that case.

use rpv_core::{AudioDecoder, Codec, Demuxer, StreamKind};
use rpv_ogg::OggDemuxer;
use rpv_vorbis::Decoder;
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    time::{Duration, Instant},
};

const SEED: u64 = 0x5250_5656_4f52_4231; // "RPVVORB1"

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut value = self.0;
        value ^= value << 13;
        value ^= value >> 7;
        value ^= value << 17;
        self.0 = value;
        value
    }

    fn below(&mut self, limit: usize) -> usize {
        if limit == 0 {
            0
        } else {
            (self.next() % limit as u64) as usize
        }
    }
}

fn mutate(data: &mut [u8], rng: &mut Rng) {
    if data.is_empty() {
        return;
    }
    let changes = 1 + rng.below(8);
    for _ in 0..changes {
        let at = rng.below(data.len());
        let bit = 1u8 << rng.below(8);
        match rng.below(3) {
            0 => data[at] ^= bit,
            1 => data[at] = rng.next() as u8,
            _ => data[at] = data[at].wrapping_add(1),
        }
    }
}

#[test]
fn mutations_do_not_panic() {
    let seconds: u64 = std::env::var("RPV_FUZZ_SECS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(2);
    let seed = std::env::var("RPV_FUZZ_SEED")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(SEED);
    let bytes = include_bytes!("data/tos.ogg").to_vec();
    let mut demux = OggDemuxer::from_bytes(bytes).expect("fixture opens");
    let stream = demux
        .streams()
        .iter()
        .find(|stream| stream.kind == StreamKind::Audio && stream.codec == Codec::Vorbis)
        .expect("fixture has Vorbis")
        .clone();
    let mut packets = Vec::new();
    while let Some(packet) = demux.read_packet().expect("fixture packet") {
        if packet.stream == stream.index {
            packets.push(packet.data);
            if packets.len() == 24 {
                break;
            }
        }
    }
    assert!(packets.len() > 10);
    let time_base = stream.time_base;
    let base = stream.extradata.clone();
    let mut rng = Rng(seed);
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut cases = 0u64;
    while Instant::now() < deadline {
        let mut extradata = base.clone();
        if !cases.is_multiple_of(4) {
            mutate(&mut extradata, &mut rng);
        }
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            let Ok(mut decoder) = Decoder::from_extradata(&extradata, time_base) else {
                return;
            };
            for _ in 0..6 {
                let index = rng.below(packets.len());
                let mut data = packets[index].clone();
                if !cases.is_multiple_of(3) {
                    mutate(&mut data, &mut rng);
                }
                if decoder
                    .send(&rpv_core::Packet {
                        stream: stream.index,
                        pts: Some(cases as i64),
                        dts: None,
                        duration: None,
                        keyframe: true,
                        data,
                    })
                    .is_err()
                {
                    continue;
                }
                while let Ok(Some(_)) = decoder.receive() {}
            }
        }));
        assert!(outcome.is_ok(), "panic at case {cases}, seed {seed:#x}");
        cases += 1;
    }
    eprintln!(
        "vorbis fuzz: seed {seed:#x}, {cases} cases in {seconds}s ({:.0}/s)",
        cases as f64 / seconds as f64
    );
}
