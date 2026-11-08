#![allow(dead_code)]

use std::path::Path;
use std::process::{Command, Stdio};

use rpv_core::{Demuxer, StreamKind, VideoDecoder, VideoFrame};
use rpv_theora::Decoder;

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

pub fn hashes(frames: &[VideoFrame]) -> Vec<String> {
    frames.iter().map(|f| md5(&frame_bytes(f))).collect()
}

pub fn oracle_hashes(path: &Path) -> Result<Vec<String>, String> {
    let out = Command::new("/usr/bin/ffmpeg")
        .args(["-v", "error", "-threads", "1", "-i"])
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

fn drain(decoder: &mut Decoder, frames: &mut Vec<VideoFrame>) {
    while let Some(frame) = decoder.receive().expect("receive") {
        frames.push(frame);
    }
}

pub fn decode_ogg(path: &Path) -> (Vec<VideoFrame>, Option<String>) {
    let mut demux = rpv_ogg::OggDemuxer::open(path).expect("open ogg");
    let stream = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video && s.codec == rpv_core::Codec::Theora)
        .unwrap_or_else(|| panic!("{} has no theora stream", path.display()))
        .clone();
    let mut decoder = Decoder::new(&stream.extradata).expect("theora headers");
    let mut frames = Vec::new();
    let mut error = None;
    while let Some(packet) = demux.read_packet().expect("packet") {
        if packet.stream != stream.index {
            continue;
        }
        if let Err(cause) = decoder.send(&packet) {
            error = Some(cause.to_string());
            break;
        }
        drain(&mut decoder, &mut frames);
    }
    decoder.flush();
    drain(&mut decoder, &mut frames);
    (frames, error)
}

pub fn decode_mkv(path: &Path) -> (Vec<VideoFrame>, Option<String>) {
    let mut demux = rpv_mkv::MkvDemuxer::open(path).expect("open mkv");
    let stream = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video && s.codec == rpv_core::Codec::Theora)
        .unwrap_or_else(|| panic!("{} has no theora stream", path.display()))
        .clone();
    let mut decoder = Decoder::new(&stream.extradata).expect("theora headers");
    let mut frames = Vec::new();
    let mut error = None;
    while let Some(packet) = demux.read_packet().expect("packet") {
        if packet.stream != stream.index {
            continue;
        }
        if let Err(cause) = decoder.send(&packet) {
            error = Some(cause.to_string());
            break;
        }
        drain(&mut decoder, &mut frames);
    }
    decoder.flush();
    drain(&mut decoder, &mut frames);
    (frames, error)
}

pub fn decode_avi(path: &Path) -> (Vec<VideoFrame>, Option<String>) {
    let mut demux = rpv_avi::AviDemuxer::open_unpacked(path).expect("open avi");
    let stream = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap_or_else(|| panic!("{} has no video stream", path.display()))
        .clone();
    // `vp31.avi` carries fourcc VP31, which is VP3 version 1. The demuxer
    // exposes the codec family only, so the vector chooses the version.
    let version = if path
        .file_name()
        .is_some_and(|name| name.to_string_lossy().contains("vp31"))
    {
        1
    } else {
        0
    };
    let mut decoder = Decoder::vp3(version, stream.width as usize, stream.height as usize);
    let mut frames = Vec::new();
    let mut error = None;
    while let Some(packet) = demux.read_packet().expect("packet") {
        if packet.stream != stream.index {
            continue;
        }
        if let Err(cause) = decoder.send(&packet) {
            error = Some(cause.to_string());
            break;
        }
        drain(&mut decoder, &mut frames);
    }
    decoder.flush();
    drain(&mut decoder, &mut frames);
    (frames, error)
}
