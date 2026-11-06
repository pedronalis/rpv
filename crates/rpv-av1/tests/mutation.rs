use rpv_av1::Parser;
use rpv_bridge::BridgeDemuxer;
use rpv_core::{Demuxer, StreamKind};
use std::{
    path::Path,
    time::{Duration, Instant},
};

#[test]
#[ignore = "600-second CPU-only deterministic parser mutation campaign"]
fn mutation_campaign() {
    const SEED: u64 = 0x5250564156313031;
    let seconds = std::env::var("RPV_FUZZ_SECONDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(600);
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data");
    let mut paths = vec![root.join("av1.mkv")];
    paths.extend(
        std::fs::read_dir(root.join("conformance/av1/libaom"))
            .unwrap()
            .map(|e| e.unwrap().path()),
    );
    paths.extend(
        std::fs::read_dir(root.join("conformance/av1/fate"))
            .unwrap()
            .map(|e| e.unwrap().path()),
    );
    paths.sort();
    let mut corpus = Vec::new();
    for path in paths {
        let Ok(mut demux) = BridgeDemuxer::open(&path) else {
            continue;
        };
        let Some(info) = demux
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .cloned()
        else {
            continue;
        };
        let mut packets = Vec::new();
        while packets.len() < 12 {
            let Ok(Some(pkt)) = demux.read_packet() else {
                break;
            };
            if pkt.stream == info.index && pkt.data.len() <= 1 << 20 {
                packets.push(pkt);
            }
        }
        if !packets.is_empty() {
            corpus.push((info, packets));
        }
    }
    assert!(!corpus.is_empty());
    fn next(s: &mut u64) -> u64 {
        *s ^= *s << 13;
        *s ^= *s >> 7;
        *s ^= *s << 17;
        *s
    }
    let (mut state, mut count) = (SEED, 0u64);
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(seconds) {
        let (base, packets) = &corpus[next(&mut state) as usize % corpus.len()];
        let mut info = base.clone();
        if !info.extradata.is_empty() && next(&mut state).is_multiple_of(3) {
            let at = next(&mut state) as usize % info.extradata.len();
            info.extradata[at] ^= next(&mut state) as u8;
        }
        let mut packet = packets[next(&mut state) as usize % packets.len()].clone();
        if !packet.data.is_empty() {
            for _ in 0..1 + next(&mut state) % 16 {
                let at = next(&mut state) as usize % packet.data.len();
                packet.data[at] ^= next(&mut state) as u8;
            }
            if next(&mut state).is_multiple_of(4) {
                packet
                    .data
                    .truncate(next(&mut state) as usize % packet.data.len());
            }
        }
        let result = std::panic::catch_unwind(|| {
            if let Ok(mut parser) = Parser::new(&info) {
                for pkt in packets.iter().take(3) {
                    let _ = parser.push(pkt);
                }
                let _ = parser.push(&packet);
                let _ = parser.flush();
                parser.reset();
                let _ = parser.push(&packet);
            }
        });
        if result.is_err() {
            std::fs::write(root.join("../target/av1-panic-packet.bin"), &packet.data).unwrap();
            std::fs::write(
                root.join("../target/av1-panic-extradata.bin"),
                &info.extradata,
            )
            .unwrap();
            panic!("seed={SEED:#x}, iteration={count}, codec={:?}", info.codec);
        }
        count += 1;
    }
    println!(
        "seed={SEED:#x}; {count} mutations in {:.3} s; 0 panics; {} corpus streams",
        start.elapsed().as_secs_f64(),
        corpus.len()
    );
}
