use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Instant;

use rpv_core::{Demuxer, Packet, StreamKind, VideoDecoder, VideoFrame};
use rpv_mpeg4v::Decoder;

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

fn frame_bytes(frame: &VideoFrame) -> Vec<u8> {
    let mut out = Vec::new();
    for plane in &frame.planes {
        out.extend_from_slice(&plane.data);
    }
    out
}

fn decode_avi(path: &Path, limit: usize) -> Vec<VideoFrame> {
    let mut demux = rpv_avi::AviDemuxer::open_unpacked(path).unwrap();
    let video = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut decoder = Decoder::new();
    let mut frames = Vec::new();
    while frames.len() < limit {
        let Some(packet) = demux.read_packet().unwrap() else {
            break;
        };
        if packet.stream != video.index {
            continue;
        }
        if let Err(error) = decoder.send(&packet) {
            eprintln!("send error: {error}");
            break;
        }
        while let Some(frame) = decoder.receive().unwrap() {
            frames.push(frame);
        }
    }
    decoder.flush();
    while let Some(frame) = decoder.receive().unwrap() {
        frames.push(frame);
    }
    frames
}

fn bench_avi(path: &Path, limit: usize) {
    let mut demux = rpv_avi::AviDemuxer::open_unpacked(path).unwrap();
    let video = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut decoder = Decoder::new();
    let start = Instant::now();
    let mut frames = 0usize;
    while frames < limit {
        let Some(packet) = demux.read_packet().unwrap() else {
            break;
        };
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
    eprintln!(
        "bench frames={frames} seconds={elapsed:.3} fps={:.1}",
        frames as f64 / elapsed
    );
}

fn decode_elementary(path: &Path) -> Vec<VideoFrame> {
    let data = std::fs::read(path).unwrap();
    let mut decoder = Decoder::new();
    let packet = Packet {
        stream: 0,
        pts: Some(0),
        dts: Some(0),
        duration: None,
        keyframe: true,
        data,
    };
    if let Err(error) = decoder.send(&packet) {
        eprintln!("send error: {error}");
    }
    decoder.flush();
    let mut frames = Vec::new();
    while let Some(frame) = decoder.receive().unwrap() {
        frames.push(frame);
    }
    frames
}

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("path");
    let mut limit = usize::MAX;
    let mut raw = false;
    let mut bench = false;
    for arg in args {
        if arg == "--raw" {
            raw = true;
        } else if arg == "--bench" {
            bench = true;
        } else if let Ok(value) = arg.parse() {
            limit = value;
        }
    }
    let path = Path::new(&path);
    if bench {
        bench_avi(path, limit);
        return;
    }
    let frames = if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("avi"))
    {
        decode_avi(path, limit)
    } else {
        decode_elementary(path)
    };
    if raw {
        let mut out = Vec::new();
        for frame in &frames {
            out.extend_from_slice(&frame_bytes(frame));
        }
        std::fs::write("raw.out", out).unwrap();
        eprintln!("frames={}", frames.len());
        return;
    }
    let first = frames.first().expect("no frames");
    println!("#dimensions 0: {}x{}", first.width, first.height);
    for frame in frames.iter().take(limit) {
        println!(
            "0, {}, {}, 1, {}, {}",
            frame.pts,
            frame.pts,
            frame_bytes(frame).len(),
            md5(&frame_bytes(frame))
        );
    }
    eprintln!("frames={}", frames.len().min(limit));
}
