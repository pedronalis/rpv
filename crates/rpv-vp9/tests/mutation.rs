use rpv_bridge::BridgeDemuxer;
use rpv_core::{Demuxer, StreamKind};
use rpv_vp9::Parser;
use std::{
    path::Path,
    time::{Duration, Instant},
};

#[test]
#[ignore = "600-second CPU-only deterministic parser mutation campaign"]
fn mutation_campaign() {
    const SEED: u64 = 0x5250565650393031;
    let seconds = std::env::var("RPV_FUZZ_SECONDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(600);
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data");
    let mut paths = vec![root.join("mp4-vp9.mp4")];
    let manifest = std::fs::read_to_string(root.join("../scripts/conformance.sha256")).unwrap();
    paths.extend(
        manifest
            .lines()
            .filter_map(|l| l.split_once("  ").map(|(_, p)| p))
            .filter(|p| p.starts_with("test-data/conformance/vp9/") && !p.ends_with("/md5sum"))
            .map(|p| root.join("..").join(p)),
    );
    paths.sort();
    let mut corpus = Vec::new();
    for path in paths {
        let Ok(mut demux) = BridgeDemuxer::open(&path) else {
            println!("fuzz demux rejected {}", path.display());
            continue;
        };
        let Some(info) = demux
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .cloned()
        else {
            println!("fuzz no video {}", path.display());
            continue;
        };
        let mut packets = Vec::new();
        while packets.len() < 12 {
            let Ok(Some(pkt)) = demux.read_packet() else {
                break;
            };
            if pkt.stream == info.index && pkt.data.len() <= 64 * 1024 * 1024 {
                packets.push(pkt);
            }
        }
        if !packets.is_empty() {
            corpus.push((info, packets));
        } else {
            println!("no bounded packet in fuzz corpus: {}", path.display());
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
            std::fs::write(root.join("../target/vp9-panic-packet.bin"), &packet.data).unwrap();
            std::fs::write(
                root.join("../target/vp9-panic-extradata.bin"),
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
