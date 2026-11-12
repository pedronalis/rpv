//! Decodes the first video stream of an MS-MPEG-4 AVI/ASF with the native
//! decoder and compares each frame's MD5 with FFmpeg's framemd5.
//!
//! `cargo run --release --example msmpeg4_framemd5 -- <file> [frame limit]`
use std::path::Path;
use std::process::Command;
use std::time::Instant;

use rpv_core::md5::md5_hex;
use rpv_core::{Demuxer, StreamKind, VideoDecoder};
use rpv_mpeg4v::msmpeg4::{Decoder, Version};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = Path::new(&args[1]);
    let limit: usize = args.get(2).map_or(usize::MAX, |v| v.parse().unwrap());
    let mut demux: Box<dyn Demuxer> = if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("avi"))
    {
        Box::new(rpv_avi::AviDemuxer::open(path).unwrap())
    } else {
        Box::new(rpv_asf::AsfDemuxer::open(path).unwrap())
    };
    let video = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let version = Version::from_codec(&video.codec).expect("MS-MPEG-4 stream");
    let mut decoder = Decoder::new(version, video.width, video.height).unwrap();
    let mut ours = Vec::new();
    let start = Instant::now();
    let mut decode_time = 0.0;
    while ours.len() < limit {
        let Some(packet) = demux.read_packet().unwrap() else {
            break;
        };
        if packet.stream != video.index {
            continue;
        }
        let t = Instant::now();
        decoder.send(&packet).unwrap();
        while let Some(frame) = decoder.receive().unwrap() {
            decode_time += t.elapsed().as_secs_f64();
            let mut bytes = Vec::new();
            for plane in &frame.planes {
                bytes.extend_from_slice(&plane.data);
            }
            if let Ok(dump) = std::env::var("MSMPEG4_DUMP") {
                use std::io::Write;
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(dump)
                    .unwrap()
                    .write_all(&bytes)
                    .unwrap();
            }
            ours.push(md5_hex(&bytes));
        }
    }
    let wall = start.elapsed().as_secs_f64();
    eprintln!(
        "{version:?} {}x{}: {} frames, decode {decode_time:.2}s ({:.0} fps), wall {wall:.2}s",
        video.width,
        video.height,
        ours.len(),
        ours.len() as f64 / decode_time.max(1e-9)
    );
    // The CLI default, then the C reference: without +bitexact FFmpeg's x86
    // no-rounding half-pel kernels average approximately (one LSB off).
    for bitexact in [false, true] {
        let mut command = Command::new("/usr/bin/ffmpeg");
        command.args(["-v", "error"]);
        if bitexact {
            command.args(["-flags", "+bitexact"]);
        }
        command.arg("-i").arg(path);
        if limit != usize::MAX {
            command.args(["-frames:v", &limit.to_string()]);
        }
        command.args([
            "-map", "0:v:0", "-f", "framemd5", "-pix_fmt", "yuv420p", "-",
        ]);
        let out = command.output().unwrap();
        let want: Vec<String> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|l| !l.starts_with('#') && !l.is_empty())
            .map(|l| l.rsplit(',').next().unwrap().trim().to_string())
            .collect();
        let equal = ours.iter().zip(&want).filter(|(a, b)| a == b).count();
        let first_diff = ours.iter().zip(&want).position(|(a, b)| a != b);
        println!(
            "{}: ours {} ffmpeg {} equal {} first difference {:?}",
            if bitexact { "bitexact" } else { "default" },
            ours.len(),
            want.len(),
            equal,
            first_diff
        );
    }
}
