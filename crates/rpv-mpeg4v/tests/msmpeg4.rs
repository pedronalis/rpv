//! MS-MPEG-4 v1/v2/v3 against FFmpeg's frames.
//!
//! The reference is FFmpeg's C path (`-flags +bitexact`). The plain CLI on
//! x86 swaps in approximate SIMD kernels for the no-rounding half-pel average
//! that version 3 flip-flop pictures use, which moves chroma by one LSB on a
//! few blocks (`v3-noise-q31-g300.avi` and `v3-div3-mp3.avi` show it from their third
//! picture).
mod support;

use std::path::{Path, PathBuf};
use std::process::Command;

use rpv_core::md5::md5_hex;
use rpv_core::{Demuxer, StreamKind, VideoDecoder};
use rpv_mpeg4v::msmpeg4::{Decoder, Version};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn open(path: &Path) -> Box<dyn Demuxer> {
    let avi = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("avi"));
    if avi {
        Box::new(rpv_avi::AviDemuxer::open(path).expect("open avi"))
    } else {
        Box::new(rpv_asf::AsfDemuxer::open(path).expect("open asf"))
    }
}

/// Per-frame MD5 of the first `limit` frames and the stream's version.
fn decode(path: &Path, limit: usize) -> (Version, Vec<String>) {
    let mut demux = open(path);
    let video = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .expect("video stream")
        .clone();
    let version = Version::from_codec(&video.codec).expect("MS-MPEG-4 stream");
    let mut decoder = Decoder::new(version, video.width, video.height).expect("decoder");
    let mut hashes = Vec::new();
    while hashes.len() < limit {
        let Some(packet) = demux.read_packet().expect("packet") else {
            break;
        };
        if packet.stream != video.index {
            continue;
        }
        decoder.send(&packet).expect("send");
        while let Some(frame) = decoder.receive().expect("receive") {
            let mut bytes = Vec::new();
            for plane in &frame.planes {
                bytes.extend_from_slice(&plane.data);
            }
            hashes.push(md5_hex(&bytes));
        }
    }
    hashes.truncate(limit);
    (version, hashes)
}

fn ffmpeg(path: &Path, bitexact: bool, limit: usize) -> Vec<String> {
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
    support::oracle::parse_framemd5(command.output().expect("run ffmpeg"))
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn equal(a: &[String], b: &[String]) -> usize {
    a.iter().zip(b).filter(|(x, y)| x == y).count()
}

#[test]
fn fixtures_match_the_reference_frames() {
    let dir = root().join("crates/rpv-mpeg4v/tests/data/msmpeg4");
    let files = support::oracle::verify_corpus(&dir, include_str!("data/msmpeg4/SHA256SUMS"))
        .expect("pinned fixtures");
    assert_eq!(files.len(), 11);
    let mut versions = Vec::new();
    for path in files {
        let want: Vec<String> = std::fs::read_to_string(path.with_extension("md5"))
            .expect("expected hashes")
            .lines()
            .map(str::to_owned)
            .collect();
        let (version, got) = decode(&path, usize::MAX);
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        assert!(!want.is_empty(), "{name}");
        assert_eq!(got, want, "{name}");
        versions.push(version);
    }
    assert!(versions.contains(&Version::V2) && versions.contains(&Version::V3));
}

#[test]
fn odd_sizes_crop_the_macroblock_grid() {
    let path = root().join("crates/rpv-mpeg4v/tests/data/msmpeg4/v3-odd.avi");
    let mut demux = open(&path);
    let video = demux.streams()[0].clone();
    assert_eq!((video.width, video.height), (201, 137));
    let mut decoder = Decoder::new(Version::V3, video.width, video.height).unwrap();
    let packet = demux.read_packet().unwrap().unwrap();
    decoder.send(&packet).unwrap();
    let frame = decoder.receive().unwrap().expect("one picture per packet");
    assert_eq!((frame.width, frame.height), (201, 137));
    assert_eq!(frame.planes[0].data.len(), 201 * 137);
    assert_eq!(frame.planes[1].data.len(), 101 * 69);
}

/// One sample per fourcc family, from FATE and samples.ffmpeg.org
/// (`scripts/fetch-msmpeg4-samples.sh`).
#[test]
#[ignore = "public MS-MPEG-4 samples against the FFmpeg CLI"]
fn public_samples_match_ffmpeg() {
    let dir = root().join("target/fate/msmpeg4");
    let files = support::oracle::verify_corpus(&dir, include_str!("data/msmpeg4-samples.sha256"))
        .expect("run scripts/fetch-msmpeg4-samples.sh");
    for path in files {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let (version, ours) = decode(&path, usize::MAX);
        let exact = ffmpeg(&path, true, usize::MAX);
        let cli = ffmpeg(&path, false, usize::MAX);
        let matched = equal(&ours, &exact);
        println!(
            "{name} {version:?}: {} frames, {matched} equal to +bitexact, {} to the default CLI",
            ours.len(),
            equal(&ours, &cli)
        );
        assert_eq!(ours.len(), exact.len(), "{name}");
        // Several samples are the first megabytes of a longer file: their
        // last packet is cut, and FFmpeg's error concealment of the missing
        // macroblocks is not reproduced (this decoder repeats the reference).
        let truncated = ["COL1-sample.avi", "DIV5-ayaneshk-test.avi", "MPG3-mpg3.avi"];
        let tolerated = usize::from(truncated.contains(&name.as_str()));
        assert!(matched + tolerated >= exact.len(), "{name}");
        assert_eq!(
            ours[..exact.len() - tolerated],
            exact[..exact.len() - tolerated],
            "{name}"
        );
    }
}

/// Fixtures against the plain CLI: equal except where the approximate
/// no-rounding kernel is used.
#[test]
#[ignore = "runs the installed FFmpeg CLI"]
fn fixtures_against_the_default_cli() {
    let dir = root().join("crates/rpv-mpeg4v/tests/data/msmpeg4");
    let files = support::oracle::verify_corpus(&dir, include_str!("data/msmpeg4/SHA256SUMS"))
        .expect("pinned fixtures");
    for path in files {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let (_, ours) = decode(&path, usize::MAX);
        assert_eq!(ours, ffmpeg(&path, true, usize::MAX), "{name}");
        let cli = ffmpeg(&path, false, usize::MAX);
        println!(
            "{name}: {} of {} equal to the default CLI",
            equal(&ours, &cli),
            cli.len()
        );
        // Version 3 flip-flop pictures with half-pel chroma: see the top.
        if !["v3-noise-q31-g300.avi", "v3-div3-mp3.avi"].contains(&name.as_str()) {
            assert_eq!(ours, cli, "{name}");
        }
    }
}

/// Pedro's DivX 3 episodes (read-only external drive): set
/// `RPV_MSMPEG4_REAL=<file>[:frames]`.
#[test]
#[ignore = "real DivX 3 AVI on an external drive"]
fn real_episode_matches_ffmpeg() {
    let spec = std::env::var("RPV_MSMPEG4_REAL").expect("RPV_MSMPEG4_REAL=<file>[:frames]");
    let (file, limit) = match spec.rsplit_once(':') {
        Some((file, frames)) if frames.parse::<usize>().is_ok() => {
            (file.to_owned(), frames.parse().unwrap())
        }
        _ => (spec.clone(), usize::MAX),
    };
    let path = Path::new(&file);
    let start = std::time::Instant::now();
    let (_, ours) = decode(path, limit);
    let seconds = start.elapsed().as_secs_f64();
    let exact = ffmpeg(path, true, limit);
    let cli = ffmpeg(path, false, limit);
    println!(
        "{} frames in {seconds:.1}s ({:.0} fps): {} equal to +bitexact, {} to the default CLI",
        ours.len(),
        ours.len() as f64 / seconds,
        equal(&ours, &exact),
        equal(&ours, &cli)
    );
    assert_eq!(ours, exact);
}
