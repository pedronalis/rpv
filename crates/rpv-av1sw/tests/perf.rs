use rpv_av1sw::Decoder;
use rpv_bridge::BridgeDemuxer;
use rpv_core::{Demuxer, StreamKind, VideoDecoder};
use std::time::Instant;

/// Decode throughput of `RPV_PERF_FILE` (required) with
/// `RPV_AV1SW_THREADS` workers (default 1, 0 for the available parallelism).
#[test]
#[ignore = "throughput of a local file, run in release"]
fn throughput() {
    let path = std::env::var("RPV_PERF_FILE").expect("RPV_PERF_FILE");
    let mut demux = BridgeDemuxer::open(std::path::Path::new(&path)).unwrap();
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut packets = Vec::new();
    while let Some(p) = demux.read_packet().unwrap() {
        if p.stream == info.index {
            packets.push(p);
        }
    }
    let start = Instant::now();
    let mut dec = Decoder::new(&info).unwrap();
    dec.set_threads(std::env::var("RPV_AV1SW_THREADS").map_or(1, |v| v.parse().unwrap()));
    let mut frames = 0usize;
    for p in &packets {
        dec.send(p).unwrap();
        while dec.receive().unwrap().is_some() {
            frames += 1;
        }
    }
    dec.drain().unwrap();
    while dec.receive().unwrap().is_some() {
        frames += 1;
    }
    let secs = start.elapsed().as_secs_f64();
    println!(
        "{} pacotes, {frames} quadros em {secs:.3}s = {:.2} quadros/s",
        packets.len(),
        frames as f64 / secs
    );
}
