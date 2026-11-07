//! Streaming comparison against FFmpeg on a real Matroska Vorbis track (read-only).
//!
//! ```text
//! RPV_VORBIS_REAL=/media/SSD/.../episode.mkv \
//!   nice -n 19 cargo test -j 4 -p rpv-vorbis --test real -- --ignored --nocapture
//! ```
//!
//! Set `RPV_VORBIS_REAL_SECONDS=60` to stop after an excerpt instead of decoding the whole file.

use rpv_core::{AudioDecoder, Codec, Demuxer, StreamKind};
use rpv_mkv::MkvDemuxer;
use rpv_vorbis::Decoder;
use std::{
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

fn ffmpeg_bin() -> std::ffi::OsString {
    std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| "ffmpeg".into())
}

fn default_file() -> PathBuf {
    let list = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/vorbis-real-files.txt");
    let text = std::fs::read_to_string(list).expect("scan target/vorbis-real-files.txt first");
    let first = text
        .lines()
        .map(|line| line.split('\t').next().unwrap_or(""))
        .find(|path| !path.is_empty())
        .expect("at least one real Vorbis file");
    PathBuf::from(first)
}

#[test]
#[ignore = "reads a real media file from /media/SSD"]
fn real_track_matches_ffmpeg() {
    let path = std::env::var("RPV_VORBIS_REAL")
        .map(PathBuf::from)
        .unwrap_or_else(|_| default_file());
    let seconds = std::env::var("RPV_VORBIS_REAL_SECONDS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok());
    let mut demux = MkvDemuxer::open(&path).expect("open real mkv");
    let stream = demux
        .streams()
        .iter()
        .find(|stream| stream.kind == StreamKind::Audio && stream.codec == Codec::Vorbis)
        .expect("real file has Vorbis")
        .clone();
    let audio_ordinal = demux
        .streams()
        .iter()
        .filter(|info| info.kind == StreamKind::Audio)
        .position(|info| info.index == stream.index)
        .unwrap_or(0);
    let map = format!("0:a:{audio_ordinal}");
    let mut decoder = Decoder::new(&stream).expect("decoder");
    let mut child = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-threads", "2", "-i"])
        .arg(&path)
        .args(["-map", &map, "-f", "f32le", "-"])
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("ffmpeg starts");
    let mut pipe = child.stdout.take().expect("ffmpeg stdout");
    let mut expected = vec![0u8; 16384 * 4];
    let mut worst = 0.0f32;
    let mut worst_at = 0usize;
    let mut total_frames = 0usize;
    let mut frames = 0usize;
    let mut packet_index = 0usize;
    let mut first_bad = None;
    let target = seconds.map(|seconds| seconds as usize * stream.sample_rate as usize);
    'outer: while let Some(packet) = demux.read_packet().expect("packet") {
        if packet.stream != stream.index {
            continue;
        }
        packet_index += 1;
        decoder.send(&packet).expect("send");
        while let Some(frame) = decoder.receive().expect("receive") {
            let bytes = frame.samples.len() * 4;
            if expected.len() < bytes {
                expected.resize(bytes, 0);
            }
            if pipe.read_exact(&mut expected[..bytes]).is_err() {
                panic!("ffmpeg ended before our frame {frames}");
            }
            for (index, sample) in frame.samples.iter().enumerate() {
                let reference =
                    f32::from_le_bytes(expected[index * 4..index * 4 + 4].try_into().unwrap());
                let error = (sample - reference).abs();
                if error > 1e-6 && first_bad.is_none() {
                    first_bad = Some((packet_index, frames, total_frames + index, error));
                }
                if error > worst {
                    worst = error;
                    worst_at = total_frames + index;
                }
            }
            total_frames += frame.samples.len() / frame.channels as usize;
            frames += 1;
            if target.is_some_and(|target| total_frames >= target) {
                break 'outer;
            }
        }
    }
    if target.is_none() {
        let mut extra = [0u8; 1];
        let extra = pipe.read(&mut extra).unwrap_or(0);
        assert_eq!(extra, 0, "ffmpeg produced more samples than the decoder");
        let status = child.wait().expect("ffmpeg waits");
        assert!(status.success(), "ffmpeg failed: {status}");
    } else {
        let _ = child.kill();
        let _ = child.wait();
    }
    eprintln!(
        "setup: codebooks={} floors={} residues={:?} mappings={:?} modes={:?}",
        decoder.setup().codebooks.len(),
        decoder.setup().floors.len(),
        decoder
            .setup()
            .residues
            .iter()
            .map(|r| r.residue_type)
            .collect::<Vec<_>>(),
        decoder.setup().mappings,
        decoder.setup().modes
    );
    eprintln!("first_bad={first_bad:?}");
    println!(
        "{}: {} frames / {} samples, worst {worst:e} at {worst_at}",
        path.display(),
        frames,
        total_frames
    );
    // Same f32 headroom measured on the FATE corpus; real tracks use the same kernels.
    assert!(worst <= 1e-6, "worst error {worst:e} at sample {worst_at}");
}
