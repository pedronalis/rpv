#![allow(dead_code)]
use rpv_asf::AsfDemuxer;
use rpv_core::{AudioCoding, Demuxer, StreamInfo, StreamKind};
use rpv_wma::Decoder;
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

/// The first audio stream of an ASF file with its coding parameters and packets.
pub struct Stream {
    pub info: StreamInfo,
    pub coding: AudioCoding,
    pub packets: Vec<Vec<u8>>,
}

/// The stream parameters from the native ASF demuxer with FFmpeg's own packet split, so a
/// comparison exercises only the decoder.
pub fn read_with_ffmpeg_packets(path: &Path) -> Stream {
    let demux = AsfDemuxer::open(path).unwrap();
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Audio)
        .unwrap()
        .clone();
    let coding = demux.audio_coding(info.index);
    let tool = |name: &str| {
        let default = format!("/usr/bin/{name}");
        let variable = format!("RPV_{}", name.to_uppercase());
        std::env::var_os(variable).unwrap_or_else(|| default.into())
    };
    let probe = Command::new(tool("ffprobe"))
        .args([
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_entries",
            "packet=size",
        ])
        .args(["-of", "csv=p=0"])
        .arg(path)
        .output()
        .unwrap();
    assert!(probe.status.success());
    let raw = Command::new(tool("ffmpeg"))
        .args(["-v", "error", "-nostdin", "-i"])
        .arg(path)
        .args(["-map", "0:a:0", "-c", "copy", "-f", "data", "-"])
        .output()
        .unwrap();
    assert!(raw.status.success());
    let mut at = 0;
    let packets = String::from_utf8(probe.stdout)
        .unwrap()
        .lines()
        .map(|line| {
            let size: usize = line.trim().trim_end_matches(',').parse().unwrap();
            at += size;
            raw.stdout[at - size..at].to_vec()
        })
        .collect();
    assert_eq!(at, raw.stdout.len());
    Stream {
        info,
        coding,
        packets,
    }
}

pub fn read_asf(path: &Path) -> Stream {
    let mut demux = AsfDemuxer::open(path).unwrap();
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Audio)
        .unwrap()
        .clone();
    let coding = demux.audio_coding(info.index);
    let mut packets = Vec::new();
    while let Some(packet) = demux.read_packet().unwrap() {
        if packet.stream == info.index {
            packets.push(packet.data);
        }
    }
    Stream {
        info,
        coding,
        packets,
    }
}

/// Native decode of every packet plus the end-of-stream tail, interleaved; also returns the
/// indices of rejected packets (which, as in FFmpeg, produce no samples).
pub fn decode(stream: &Stream) -> (Vec<f32>, Vec<usize>) {
    let mut decoder = Decoder::new(&stream.info, stream.coding).unwrap();
    let mut out = Vec::new();
    let mut errors = Vec::new();
    for (index, packet) in stream.packets.iter().enumerate() {
        match decoder.decode_packet(packet) {
            Ok(samples) => out.extend(samples),
            Err(rpv_core::Error::Invalid(_)) => errors.push(index),
            Err(error) => panic!("packet {index}: {error}"),
        }
    }
    out.extend(decoder.drain());
    (out, errors)
}

/// FFmpeg's interleaved float decode of the first audio stream.
pub fn ffmpeg(path: &Path) -> Vec<f32> {
    let output =
        Command::new(std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| "/usr/bin/ffmpeg".into()))
            .args(["-v", "error", "-nostdin", "-threads", "1", "-i"])
            .arg(path)
            .args(["-map", "0:a:0", "-f", "f32le", "-"])
            .output()
            .unwrap();
    assert!(output.status.success(), "{path:?}");
    output
        .stdout
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c))
        .collect()
}

pub struct Comparison {
    pub samples: usize,
    pub peak: f32,
    pub rms: f64,
    /// The largest per-frame peak error, frame by frame.
    pub frame_peaks: Vec<f32>,
}

pub fn compare(actual: &[f32], expected: &[f32], frame: usize, context: &str) -> Comparison {
    assert_eq!(actual.len(), expected.len(), "{context}: sample count");
    let mut squared = 0f64;
    let frame_peaks: Vec<f32> = actual
        .chunks(frame.max(1))
        .zip(expected.chunks(frame.max(1)))
        .map(|(a, e)| {
            a.iter().zip(e).fold(0f32, |peak, (a, e)| {
                assert!(a.is_finite(), "{context}");
                squared += f64::from(a - e).powi(2);
                peak.max((a - e).abs())
            })
        })
        .collect();
    Comparison {
        samples: actual.len(),
        peak: frame_peaks.iter().copied().fold(0.0, f32::max),
        rms: (squared / actual.len().max(1) as f64).sqrt(),
        frame_peaks,
    }
}
