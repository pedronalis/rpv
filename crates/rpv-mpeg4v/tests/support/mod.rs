#![allow(dead_code)]
#[path = "../../../../tests/support/video_oracle.rs"]
pub mod oracle;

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
    let data =
        std::fs::read(path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    let mut decoder = Decoder::new();
    let mut frames = Vec::new();
    let mut error = None;
    let ends = data
        .windows(4)
        .enumerate()
        .filter(|(_, w)| *w == [0, 0, 1, 0xb6])
        .map(|(at, _)| at)
        .skip(1)
        .chain(std::iter::once(data.len()));
    let mut start = 0;
    for end in ends {
        let packet = Packet {
            stream: 0,
            pts: None,
            dts: None,
            duration: None,
            keyframe: true,
            data: data[start..end].to_vec(),
        };
        start = end;
        if let Err(cause) = decoder.send(&packet) {
            error = Some(cause.to_string());
            break;
        }
        while let Some(frame) = decoder.receive().expect("receive") {
            frames.push(frame);
        }
    }
    decoder.drain().expect("drain MPEG-4 EOF");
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
    decoder.drain().expect("drain MPEG-4 EOF");
    while let Some(frame) = decoder.receive().expect("receive") {
        frames.push(frame);
    }
    (frames, error)
}

pub fn decode_avi_limit(path: &Path, limit: usize) -> (Vec<VideoFrame>, Option<String>) {
    let mut demux = rpv_avi::AviDemuxer::open_unpacked(path)
        .unwrap_or_else(|error| panic!("open {}: {error}", path.display()));
    let video = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap_or_else(|| panic!("{} has no video stream", path.display()))
        .clone();
    let mut decoder = Decoder::new();
    let mut frames = Vec::new();
    let mut error = None;
    while frames.len() < limit {
        let Some(packet) = demux.read_packet().expect("read avi packet") else {
            break;
        };
        if packet.stream != video.index {
            continue;
        }
        if let Err(cause) = decoder.send(&packet) {
            error = Some(cause.to_string());
            break;
        }
        while let Some(frame) = decoder.receive().expect("receive") {
            frames.push(frame);
            if frames.len() == limit {
                return (frames, error);
            }
        }
    }
    decoder.drain().expect("drain MPEG-4 EOF");
    while let Some(frame) = decoder.receive().expect("receive") {
        frames.push(frame);
        if frames.len() == limit {
            return (frames, error);
        }
    }
    (frames, error)
}

pub fn oracle_hashes_cpu0(path: &Path, limit: usize) -> Result<Vec<String>, String> {
    // The installed CLI selects inexact SIMD half-pel kernels and the Xvid
    // IDCT. FATE and the portable reference are the C paths, so disable SIMD
    // and force the simple IDCT when comparing large real files.
    let out = Command::new("/usr/bin/ffmpeg")
        .args(["-v", "error", "-threads", "1", "-cpuflags", "0"])
        .args(["-idct", "simple", "-i"])
        .arg(path)
        .args([
            "-frames:v",
            &limit.to_string(),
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
        .map_err(|error| format!("run ffmpeg on {}: {error}", path.display()))?;
    oracle::parse_framemd5(out).map_err(|e| format!("{}: {e}", path.display()))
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

pub fn oracle_hashes(path: &Path, bitexact: bool) -> Result<Vec<String>, String> {
    // FATE pins the plain integer IDCT and compares native frame sizes: the
    // Xvid IDCT and the CLI's automatic scaler are not part of the decoder.
    let mut command = Command::new("/usr/bin/ffmpeg");
    command.args(["-v", "error", "-threads", "1"]);
    if bitexact {
        // FATE pins bit-exact output. Without this flag FFmpeg deliberately
        // picks faster, inexact half-pel kernels that differ by one LSB.
        command.args(["-flags", "+bitexact"]);
    }
    let out = command
        .args(["-idct", "simple", "-i"])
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
        .map_err(|error| format!("run ffmpeg on {}: {error}", path.display()))?;
    oracle::parse_framemd5(out).map_err(|e| format!("{}: {e}", path.display()))
}
