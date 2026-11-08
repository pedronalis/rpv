use std::path::Path;
use std::time::Instant;

use rpv_bridge::BridgeDemuxer;
use rpv_core::{Demuxer, StreamKind, VideoDecoder};
use rpv_mpeg2v::Decoder;

fn main() {
    let path = std::env::args().nth(1).expect("path");
    let mut demux = BridgeDemuxer::open(Path::new(&path)).unwrap();
    let video = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let start = Instant::now();
    let mut decoder = Decoder::new();
    let mut frames = 0u64;
    while let Some(packet) = demux.read_packet().unwrap() {
        if packet.stream != video.index {
            continue;
        }
        decoder.send(&packet).unwrap();
        while decoder.receive().unwrap().is_some() {
            frames += 1;
        }
    }
    decoder.flush();
    while decoder.receive().unwrap().is_some() {
        frames += 1;
    }
    let elapsed = start.elapsed().as_secs_f64();
    println!(
        "{frames} frames in {elapsed:.3} s ({:.1} fps)",
        frames as f64 / elapsed
    );
}
