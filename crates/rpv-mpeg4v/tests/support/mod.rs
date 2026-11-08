#![allow(dead_code)]

use std::path::Path;
use std::process::{Command, Stdio};

use rpv_core::{Demuxer, Packet, StreamKind, VideoDecoder, VideoFrame};
use rpv_mpeg4v::Decoder;

pub fn decode(path: &Path) -> (Vec<VideoFrame>, Option<String>) {
    if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("avi"))
    {
        return decode_avi(path);
    }
    let data = std::fs::read(path).expect("read elementary stream");
    let mut decoder = Decoder::new();
    let packet = Packet {
        stream: 0,
        pts: Some(0),
        dts: Some(0),
        duration: None,
        keyframe: true,
        data,
    };
    let error = decoder.send(&packet).err().map(|error| error.to_string());
    decoder.flush();
    let mut frames = Vec::new();
    while let Some(frame) = decoder.receive().expect("receive") {
        frames.push(frame);
    }
    (frames, error)
}

fn decode_avi(path: &Path) -> (Vec<VideoFrame>, Option<String>) {
    let mut demux = rpv_avi::AviDemuxer::open_unpacked(path).expect("open avi");
    let video = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .expect("video stream")
        .clone();
    let mut decoder = Decoder::new();
    let mut frames = Vec::new();
    let mut error = None;
    while let Some(packet) = demux.read_packet().expect("packet") {
        if packet.stream != video.index {
            continue;
        }
        if let Err(cause) = decoder.send(&packet) {
            error = Some(cause.to_string());
            break;
        }
        while let Some(frame) = decoder.receive().expect("receive") {
            frames.push(frame);
        }
    }
    decoder.flush();
    while let Some(frame) = decoder.receive().expect("receive") {
        frames.push(frame);
    }
    (frames, error)
}

pub fn frame_bytes(frame: &VideoFrame) -> Vec<u8> {
    let mut out = Vec::new();
    for plane in &frame.planes {
        out.extend_from_slice(&plane.data);
    }
    out
}

pub fn md5(data: &[u8]) -> String {
    use std::io::Write;
    let mut child = Command::new("/usr/bin/md5sum")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("md5sum");
    child.stdin.as_mut().unwrap().write_all(data).unwrap();
    let out = child.wait_with_output().unwrap();
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string()
}

pub fn oracle_hashes(path: &Path) -> Vec<String> {
    // FATE pins the plain integer IDCT and compares native frame sizes: the
    // Xvid IDCT and the CLI's automatic scaler are not part of the decoder.
    let out = Command::new("/usr/bin/ffmpeg")
        .args([
            "-v",
            "error",
            "-threads",
            "1",
            "-idct",
            "simple",
            "-i",
        ])
        .arg(path)
        .args([
            "-noautoscale",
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
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.split(',').next_back())
        .map(|hash| hash.trim().to_string())
        .collect()
}
