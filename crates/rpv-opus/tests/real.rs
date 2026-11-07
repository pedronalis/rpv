//! Frame-by-frame timeline of real Opus files against FFmpeg (read-only).
//!
//! `target/real-opus.txt` lists the files, one path per line. The test demuxes each file with
//! `rpv-ogg`, plans the frames the Opus decoder would emit, and compares every timestamp and
//! sample count with `ffprobe -show_frames`.
//!
//! ```text
//! nice -n 19 cargo test -j 4 -p rpv-opus --release --test real -- --ignored --nocapture
//! ```

use rpv_core::{Demuxer, StreamKind};
use rpv_ogg::OggDemuxer;
use rpv_opus::Decoder;
use std::{
    path::{Path, PathBuf},
    process::Command,
};

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn ffprobe_bin() -> std::ffi::OsString {
    std::env::var_os("RPV_FFPROBE").unwrap_or_else(|| "ffprobe".into())
}

fn ffmpeg_frames(path: &Path) -> Vec<(i64, usize)> {
    let output = Command::new("nice")
        .args(["-n", "19"])
        .arg(ffprobe_bin())
        .args(["-v", "error", "-select_streams", "a:0"])
        .args([
            "-show_frames",
            "-show_entries",
            "frame=pts,nb_samples",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output()
        .expect("ffprobe runs");
    assert!(
        output.status.success(),
        "ffprobe failed on {}",
        path.display()
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| {
            let (pts, samples) = line.split_once(',').expect("pts,samples");
            (pts.parse().unwrap(), samples.parse().unwrap())
        })
        .collect()
}

#[test]
#[ignore = "reads real media files listed in target/real-opus.txt"]
fn real_files_match_ffmpeg_frame_for_frame() {
    let list = workspace().join("target/real-opus.txt");
    let text = std::fs::read_to_string(&list).expect("scan target/real-opus.txt first");
    let mut files = 0usize;
    let mut frames = 0usize;
    let mut samples = 0usize;
    for line in text.lines() {
        let path = PathBuf::from(line.split('\t').next().unwrap_or("").trim());
        if path.as_os_str().is_empty() || !path.exists() {
            continue;
        }
        let bytes = std::fs::read(&path).expect("read real file");
        let mut demux = OggDemuxer::from_bytes(bytes).expect("open ogg");
        let stream = demux
            .streams()
            .iter()
            .find(|info| info.kind == StreamKind::Audio)
            .cloned()
            .expect("audio stream");
        let mut decoder = Decoder::new(&stream).expect("decoder");
        let expected = ffmpeg_frames(&path);
        let mut got = Vec::new();
        while let Some(packet) = demux.read_packet().expect("packet") {
            if packet.stream != stream.index {
                continue;
            }
            for frame in decoder
                .plan_packet(&packet.data, packet.pts, packet.duration)
                .expect("plan")
            {
                got.push((frame.pts, frame.samples));
            }
        }
        assert_eq!(got.len(), expected.len(), "{}: frame count", path.display());
        for (index, (got, want)) in got.iter().zip(&expected).enumerate() {
            assert_eq!(got, want, "{}: frame {index}", path.display());
        }
        samples += got.iter().map(|frame| frame.1).sum::<usize>();
        frames += got.len();
        files += 1;
        eprintln!(
            "{}: {} frames, {} samples",
            path.file_name().unwrap().to_string_lossy(),
            got.len(),
            got.iter().map(|frame| frame.1).sum::<usize>()
        );
    }
    assert!(files > 0, "no real Opus files found");
    eprintln!("{files} files, {frames} frames, {samples} samples equal to FFmpeg");
}
