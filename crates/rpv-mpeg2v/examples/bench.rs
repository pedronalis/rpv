use std::path::Path;
use std::time::Instant;

use rpv_bridge::BridgeDemuxer;
use rpv_core::{Demuxer, StreamKind, VideoDecoder};
use rpv_mpeg2v::Decoder;

fn main() {
    let path = std::env::args().nth(1).expect("path");
    let start = Instant::now();
    let mut demux = BridgeDemuxer::open(Path::new(&path)).unwrap();
    let video = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut decoder = Decoder::new();
    let mut frames = 0u64;
    let mut read = 0.0f64;
    let mut decode = 0.0f64;
    loop {
        let at = Instant::now();
        let packet = demux.read_packet().unwrap();
        read += at.elapsed().as_secs_f64();
        let Some(packet) = packet else { break };
        if packet.stream != video.index {
            continue;
        }
        let at = Instant::now();
        decoder.send(&packet).unwrap();
        while decoder.receive().unwrap().is_some() {
            frames += 1;
        }
        decode += at.elapsed().as_secs_f64();
    }
    let at = Instant::now();
    decoder.drain().unwrap();
    while decoder.receive().unwrap().is_some() {
        frames += 1;
    }
    decode += at.elapsed().as_secs_f64();
    let elapsed = start.elapsed().as_secs_f64();
    println!(
        "{frames} frames in {elapsed:.3} s ({:.1} fps), demux {read:.3} s, decode {decode:.3} s ({:.1} fps)",
        frames as f64 / elapsed,
        frames as f64 / decode
    );
}
