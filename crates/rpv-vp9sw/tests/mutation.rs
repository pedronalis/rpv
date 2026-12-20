use rpv_bridge::BridgeDemuxer;
use rpv_core::{Demuxer, Packet, StreamKind, VideoDecoder};
use rpv_vp9sw::Decoder;
use std::path::Path;
use std::time::{Duration, Instant};

#[test]
#[ignore = "mutation fuzz over the 10-bit 4:4:4 path; RPV_FUZZ_SECS=600 in the full run"]
fn mutation_fuzz() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let path = root.join("test-data/conformance/vp9/fate/vp93-2-20-10bit-yuv444.webm");
    let mut demux = BridgeDemuxer::open(&path).unwrap();
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .index;
    let mut seeds = Vec::new();
    while let Some(p) = demux.read_packet().unwrap() {
        if p.stream == info {
            seeds.push(p.data);
            if seeds.len() == 4 {
                break;
            }
        }
    }
    let secs = std::env::var("RPV_FUZZ_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5u64);
    let start = Instant::now();
    let mut state = std::env::var("RPV_FUZZ_SEED")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0x5650_3900_0000_0001);
    let mut cases = 0u64;
    while start.elapsed() < Duration::from_secs(secs) {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        let seed = &seeds[(state as usize) % seeds.len()];
        let mut data = seed.clone();
        if !data.is_empty() {
            let n = 1 + (state >> 33) as usize % 8;
            for _ in 0..n {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                let at = (state as usize) % data.len();
                data[at] ^= (state >> 24) as u8 | 1;
            }
        }
        let mut dec = Decoder::new();
        if let Ok(threads) = std::env::var("RPV_THREADS") {
            dec.set_threads(threads.parse().expect("RPV_THREADS must be an integer"));
        }
        let _ = dec.send(&Packet {
            stream: 0,
            pts: Some(0),
            dts: None,
            duration: None,
            keyframe: true,
            data,
        });
        let _ = dec.drain();
        while let Ok(Some(_)) = dec.receive() {}
        cases += 1;
    }
    println!("fuzz: {cases} mutacoes em {secs}s, sem panico");
}
