use rpv_bridge::BridgeDemuxer;
use rpv_core::{Demuxer, StreamKind, VideoDecoder};
use rpv_vp9sw::Decoder;
use std::path::Path;
use std::time::Instant;

#[test]
#[ignore = "1080p throughput, run in release"]
fn throughput_1080p() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let path = std::env::var("RPV_PERF_FILE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| {
            root.join(
                "test-data/conformance/vp9/libvpx/vp90-2-bbb_1920x1080_tile_1x1_2581kbps.webm",
            )
        });
    let mut demux = BridgeDemuxer::open(&path).unwrap();
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .index;
    let mut packets = Vec::new();
    while let Some(p) = demux.read_packet().unwrap() {
        if p.stream == info {
            packets.push(p);
        }
    }
    let n = packets.len();
    let limit = std::env::var("RPV_PERF_FRAMES")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(usize::MAX);
    let threads = std::env::var("RPV_THREADS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(1);
    let start = Instant::now();
    let mut dec = Decoder::new();
    dec.set_threads(threads);
    let mut frames = 0usize;
    for p in &packets {
        dec.send(p).unwrap();
        while VideoDecoder::receive(&mut dec).unwrap().is_some() {
            frames += 1;
            if frames >= limit {
                break;
            }
        }
        if frames >= limit {
            break;
        }
    }
    if frames < limit {
        dec.drain().unwrap();
        while VideoDecoder::receive(&mut dec).unwrap().is_some() {
            frames += 1;
            if frames >= limit {
                break;
            }
        }
    }
    let secs = start.elapsed().as_secs_f64();
    println!(
        "{n} pacotes, {threads} threads, {frames} quadros em {secs:.3}s = {:.2} quadros/s",
        frames as f64 / secs
    );
}
