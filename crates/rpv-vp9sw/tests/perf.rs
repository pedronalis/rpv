use rpv_bridge::BridgeDemuxer;
use rpv_core::{Demuxer, StreamKind, VideoDecoder};
use rpv_vp9sw::Decoder;
use std::path::Path;
use std::time::Instant;

#[test]
#[ignore = "1080p throughput, run in release"]
fn throughput_1080p() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let path = root.join("test-data/conformance/vp9/libvpx/vp90-2-bbb_1920x1080_tile_1x1_2581kbps.webm");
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
    let start = Instant::now();
    let mut dec = Decoder::new();
    let mut frames = 0usize;
    for p in &packets {
        dec.send(p).unwrap();
        while VideoDecoder::receive(&mut dec).unwrap().is_some() {
            frames += 1;
        }
    }
    let secs = start.elapsed().as_secs_f64();
    println!("{n} pacotes, {frames} quadros em {secs:.3}s = {:.2} quadros/s", frames as f64 / secs);
}
