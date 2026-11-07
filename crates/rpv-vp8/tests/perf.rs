mod common;
use rpv_core::{Demuxer, Packet, StreamKind, VideoDecoder};
use rpv_vp8::Decoder;
use std::time::Instant;

fn measure(packets: impl Iterator<Item = Packet>, repeats: usize) -> (usize, usize, f64) {
    let packets: Vec<_> = packets.collect();
    let mut decoded = 0usize;
    let mut bytes = 0usize;
    let start = Instant::now();
    for _ in 0..repeats {
        let mut dec = Decoder::new();
        for packet in &packets {
            dec.send(packet).unwrap();
            while let Some(frame) = VideoDecoder::receive(&mut dec).unwrap() {
                decoded += 1;
                bytes += frame.planes.iter().map(|p| p.data.len()).sum::<usize>();
            }
        }
    }
    (decoded, bytes, start.elapsed().as_secs_f64())
}

#[test]
#[ignore = "release throughput measurement on a FATE vector"]
fn fate_throughput() {
    let Some(path) = common::vectors()
        .into_iter()
        .find(|p| p.to_string_lossy().ends_with("017.ivf"))
    else {
        println!("sem vetores FATE em target/vp8fate; medicao pulada");
        return;
    };
    let frames = common::ivf_frames(&std::fs::read(path).unwrap());
    let packets = frames.into_iter().map(|(data, ts)| Packet {
        stream: 0,
        pts: Some(ts / 1000),
        dts: None,
        duration: None,
        keyframe: true,
        data,
    });
    let (decoded, bytes, elapsed) = measure(packets, 20);
    println!(
        "{decoded} quadros em {elapsed:.3}s = {:.1} quadros/s ({:.1} MiB/s de YUV)",
        decoded as f64 / elapsed,
        bytes as f64 / elapsed / (1024.0 * 1024.0)
    );
}

#[test]
#[ignore = "release throughput measurement on target/vp8-720p.webm"]
fn webm_throughput() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/vp8-720p.webm");
    if !path.exists() {
        println!("sem target/vp8-720p.webm; medicao pulada");
        return;
    }
    let mut demux = rpv_bridge::BridgeDemuxer::open(&path).unwrap();
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    assert_eq!(info.codec, rpv_core::Codec::Vp8);
    let mut packets = Vec::new();
    while let Some(pkt) = demux.read_packet().unwrap() {
        if pkt.stream == info.index {
            packets.push(pkt);
        }
    }
    let n = packets.len();
    let (decoded, bytes, elapsed) = measure(packets.into_iter(), 5);
    println!(
        "{n} pacotes x5: {decoded} quadros em {elapsed:.3}s = {:.1} quadros/s ({:.1} MiB/s de YUV)",
        decoded as f64 / elapsed,
        bytes as f64 / elapsed / (1024.0 * 1024.0)
    );
}
