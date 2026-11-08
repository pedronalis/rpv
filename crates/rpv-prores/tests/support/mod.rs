#![allow(dead_code)]

use std::path::Path;
use std::process::{Command, Stdio};

use rpv_core::{Demuxer, Packet, StreamKind, VideoDecoder, VideoFrame};
use rpv_mp4::Mp4Demuxer;
use rpv_prores::Decoder;

pub fn decode(path: &Path) -> (Vec<VideoFrame>, Option<String>) {
    let mut demux =
        Mp4Demuxer::open(path).unwrap_or_else(|error| panic!("open {}: {error}", path.display()));
    let video = demux
        .streams()
        .iter()
        .find(|stream| stream.kind == StreamKind::Video)
        .unwrap_or_else(|| panic!("{} has no video stream", path.display()))
        .clone();
    let mut decoder = Decoder::new();
    let mut frames = Vec::new();
    let mut error = None;
    loop {
        let packet = match demux.read_packet() {
            Ok(Some(packet)) => packet,
            Ok(None) => break,
            Err(cause) => {
                error = Some(cause.to_string());
                break;
            }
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
        }
    }
    decoder.flush();
    while let Some(frame) = decoder.receive().expect("receive") {
        frames.push(frame);
    }
    (frames, error)
}

pub fn decode_packets(path: &Path) -> Vec<Packet> {
    let mut demux =
        Mp4Demuxer::open(path).unwrap_or_else(|error| panic!("open {}: {error}", path.display()));
    let video = demux
        .streams()
        .iter()
        .find(|stream| stream.kind == StreamKind::Video)
        .expect("video stream")
        .index;
    let mut packets = Vec::new();
    while let Some(packet) = demux.read_packet().expect("read packet") {
        if packet.stream == video {
            packets.push(packet);
        }
    }
    packets
}

pub fn target_pix_fmt(path: &Path) -> &'static str {
    let out = Command::new("/usr/bin/ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=pix_fmt",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
        ])
        .arg(path)
        .output()
        .unwrap_or_else(|error| panic!("ffprobe {}: {error}", path.display()));
    let name = String::from_utf8_lossy(&out.stdout);
    if name.contains("444") {
        "yuv444p10le"
    } else {
        "yuv422p10le"
    }
}

pub fn oracle_hashes(path: &Path, pix_fmt: &str) -> Result<Vec<String>, String> {
    let out = Command::new("/usr/bin/ffmpeg")
        .args([
            "-v",
            "error",
            "-threads",
            "1",
            "-flags",
            "+bitexact",
            "-apply_cropping",
            "0",
            "-i",
        ])
        .arg(path)
        .args([
            "-map",
            "0:v:0",
            "-vf",
            "scale=in_color_matrix=bt709:out_color_matrix=bt709:sws_dither=none",
            "-pix_fmt",
            pix_fmt,
            "-fps_mode",
            "passthrough",
            "-f",
            "framemd5",
            "-",
        ])
        .output()
        .map_err(|error| format!("run ffmpeg on {}: {error}", path.display()))?;
    if !out.status.success() && out.stdout.is_empty() {
        return Err(format!(
            "ffmpeg failed on {}: {}",
            path.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.split(',').next_back())
        .map(|hash| hash.trim().to_string())
        .collect())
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
