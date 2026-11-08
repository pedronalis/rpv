use std::io::Write;
use std::process::{Command, Stdio};

use rpv_bridge::BridgeDemuxer;
use rpv_core::{Demuxer, StreamKind, VideoDecoder};
use rpv_mpeg2v::Decoder;

fn md5(data: &[u8]) -> String {
    let mut child = Command::new("/usr/bin/md5sum")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.as_mut().unwrap().write_all(data).unwrap();
    let output = child.wait_with_output().unwrap();
    String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string()
}

fn main() {
    let path = std::env::args().nth(1).expect("path");
    let mut demux = BridgeDemuxer::open(std::path::Path::new(&path)).unwrap();
    let video = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut decoder = Decoder::new();
    let mut frames = Vec::new();
    while let Some(packet) = demux.read_packet().unwrap() {
        if packet.stream != video.index {
            continue;
        }
        decoder.send(&packet).unwrap();
        while let Some(frame) = decoder.receive().unwrap() {
            frames.push(frame);
        }
    }
    decoder.drain().unwrap();
    while let Some(frame) = decoder.receive().unwrap() {
        frames.push(frame);
    }
    let first = frames.first().expect("no frames");
    if std::env::args().nth(2).as_deref() == Some("--raw") {
        let mut out = Vec::new();
        for frame in &frames {
            for plane in &frame.planes {
                out.extend_from_slice(&plane.data);
            }
        }
        std::fs::write("raw.out", out).unwrap();
        eprintln!("frames={}", frames.len());
        return;
    }
    println!("#dimensions 0: {}x{}", first.width, first.height);
    for frame in &frames {
        let mut data = Vec::new();
        for plane in &frame.planes {
            data.extend_from_slice(&plane.data);
        }
        println!(
            "0, {}, {}, 1, {}, {}",
            frame.pts,
            frame.pts,
            data.len(),
            md5(&data)
        );
    }
    eprintln!("frames={}", frames.len());
}
