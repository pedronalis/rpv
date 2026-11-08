#![allow(dead_code)]

use std::path::Path;
use std::process::{Command, Stdio};

use rpv_bridge::BridgeDemuxer;
use rpv_core::{Demuxer, StreamKind, VideoDecoder, VideoFrame};
use rpv_mpeg2v::Decoder;

pub fn decode(path: &Path) -> Vec<VideoFrame> {
    let mut demux = BridgeDemuxer::open(path).expect("open");
    let video = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .expect("video stream")
        .clone();
    let mut decoder = Decoder::new();
    let mut frames = Vec::new();
    while let Some(packet) = demux.read_packet().expect("packet") {
        if packet.stream != video.index {
            continue;
        }
        decoder.send(&packet).expect("send");
        while let Some(frame) = decoder.receive().expect("receive") {
            frames.push(frame);
        }
    }
    decoder.drain().unwrap();
    while let Some(frame) = decoder.receive().expect("receive") {
        frames.push(frame);
    }
    frames
}

pub fn frame_bytes(frame: &VideoFrame) -> Vec<u8> {
    let mut out = Vec::new();
    for plane in &frame.planes {
        out.extend_from_slice(&plane.data);
    }
    out
}

pub fn md5(data: &[u8]) -> String {
    let mut child = Command::new("/usr/bin/md5sum")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("md5sum");
    use std::io::Write;
    child.stdin.as_mut().unwrap().write_all(data).unwrap();
    let out = child.wait_with_output().unwrap();
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string()
}

pub fn oracle_hashes(path: &Path) -> Vec<String> {
    let out =
        Command::new(std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| "/usr/bin/ffmpeg".into()))
            .args(["-v", "error", "-threads", "1", "-i"])
            .arg(path)
            .args([
                "-map",
                "0:v:0",
                "-fps_mode",
                "passthrough",
                "-f",
                "framemd5",
                "-",
            ])
            .output()
            .expect("ffmpeg");
    assert!(
        out.status.success(),
        "ffmpeg failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let hashes: Vec<_> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.split(',').next_back())
        .map(|hash| hash.trim().to_string())
        .collect();
    assert!(!hashes.is_empty(), "empty framemd5 oracle output");
    hashes
}

pub fn verify_digest(path: &Path, expected: &str) {
    let output = Command::new("/usr/bin/sha256sum")
        .arg("--")
        .arg(path)
        .output()
        .expect("sha256sum");
    assert!(output.status.success(), "cannot hash {}", path.display());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout)
            .split_whitespace()
            .next()
            .unwrap(),
        expected,
        "external sample identity changed: {}",
        path.display()
    );
}
