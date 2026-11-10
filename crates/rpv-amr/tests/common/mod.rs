#![allow(dead_code)]
use rpv_amr::{AmrDemuxer, Decoder};
use rpv_core::{Demuxer, Error, StreamInfo, StreamKind};
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

/// The AMR stream of a storage-format or 3GP file and its packets.
pub struct Stream {
    pub info: StreamInfo,
    pub packets: Vec<Vec<u8>>,
}

pub fn read(path: &Path) -> Stream {
    let bytes = std::fs::read(path).unwrap();
    let mut demux: Box<dyn Demuxer> = if rpv_amr::is_amr(&bytes) {
        Box::new(AmrDemuxer::from_bytes(bytes).unwrap())
    } else {
        Box::new(rpv_mp4::Mp4Demuxer::open(path).unwrap())
    };
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Audio)
        .unwrap()
        .clone();
    let mut packets = Vec::new();
    while let Some(packet) = demux.read_packet().unwrap() {
        if packet.stream == info.index {
            packets.push(packet.data);
        }
    }
    Stream { info, packets }
}

/// Native decode of every packet; also returns the packets that stopped early with
/// [`Error::Invalid`] (their earlier frames are kept, as in FFmpeg).
pub fn decode(stream: &Stream) -> (Vec<f32>, Vec<usize>) {
    let mut decoder = Decoder::new(&stream.info).unwrap();
    let mut out = Vec::new();
    let mut errors = Vec::new();
    for (index, packet) in stream.packets.iter().enumerate() {
        let decoded = decoder.decode_packet(packet);
        out.extend(decoded.samples);
        match decoded.error {
            None => {}
            Some(Error::Invalid(_)) => errors.push(index),
            Some(error) => panic!("packet {index}: {error}"),
        }
    }
    (out, errors)
}

/// FFmpeg's float decode of the first audio stream.
pub fn ffmpeg(path: &Path) -> Vec<f32> {
    let output =
        Command::new(std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| "/usr/bin/ffmpeg".into()))
            .args(["-v", "quiet", "-nostdin", "-threads", "1", "-i"])
            .arg(path)
            .args(["-map", "0:a:0", "-f", "f32le", "-"])
            .output()
            .unwrap();
    output
        .stdout
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect()
}

pub struct Comparison {
    pub frame_peaks: Vec<f32>,
    pub peak: f32,
    pub rms: f64,
}

/// Per-frame peak differences; both decodes must have the same length.
pub fn compare(native: &[f32], reference: &[f32], frame: usize, context: &str) -> Comparison {
    assert_eq!(native.len(), reference.len(), "{context}: sample count");
    let frame_peaks: Vec<f32> = native
        .chunks(frame)
        .zip(reference.chunks(frame))
        .map(|(a, b)| {
            a.iter()
                .zip(b)
                .map(|(x, y)| (x - y).abs())
                .fold(0.0, f32::max)
        })
        .collect();
    let peak = frame_peaks.iter().copied().fold(0.0, f32::max);
    let sum: f64 = native
        .iter()
        .zip(reference)
        .map(|(x, y)| f64::from(x - y).powi(2))
        .sum();
    Comparison {
        frame_peaks,
        peak,
        rms: (sum / native.len().max(1) as f64).sqrt(),
    }
}
