//! Decodes every PGS stream of three real Blu-ray remuxes and compares each
//! display set with FFmpeg's own `pgssub` decoder.
//!
//! Oracle method (also documented in `tests/pgs-oracle.c`): a small C program
//! opens the movie with libavformat, selects one subtitle stream, decodes it
//! with libavcodec's `hdmv_pgs_subtitle` decoder and prints, for every display
//! set, its PTS in microseconds and each rect's position, size, forced flag and
//! an FNV-1a 64 hash of its RGBA bytes. The palette is the one FFmpeg built, so
//! the hash checks the YCbCr->RGB conversion byte for byte.
//!
//! Build and run (the test does this itself):
//!   cc -O2 -o target/pgs-oracle tests/pgs-oracle.c \
//!      $(pkg-config --cflags --libs libavformat libavcodec libavutil)
//!   nice -n 10 target/pgs-oracle <file> <stream-index>
//!
//! The decoder side runs with `nice -n 10` (whole test process) and libavcodec
//! is configured with four threads, matching the task's measurement rule.
//! Nothing is written outside this workspace: `target/` holds the binary and
//! cargo's temporary output.

use rpv_core::{Codec, Demuxer, StreamKind};
use rpv_mkv::MkvDemuxer;
use rpv_pgs::DisplaySet;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Command,
};

const MOVIES: [&str; 3] = [
    "/media/SSD/Filmes/Double.Indemnity.1944.REMASTERED.70th.Anniversary.Limited.Edition.1080p.BluRay.REMUX.AVC.DTS-HD.MA.2.0-BJ/Double.Indemnity.1944.REMASTERED.70th.Anniversary.Limited.Edition.1080p.BluRay.REMUX.AVC.DTS-HD.MA.2.0-BJ.mkv",
    "/media/SSD/Filmes/Videodrome (1983) (1080p BluRay x265 HEVC 10bit AAC 1.0 Silence)/Videodrome (1983) (1080p BluRay x265 Silence).mkv",
    "/media/SSD/Filmes/Dragonslayer.1981.1080p.BluRay.Remux.AVC.TrueHD.7.1.Atmos-oldtime.Dual-CM.mkv",
];

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn oracle() -> PathBuf {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/pgs-oracle.c");
    let output = workspace().join("target/pgs-oracle");
    let stale = match (std::fs::metadata(&output), std::fs::metadata(&source)) {
        (Ok(binary), Ok(source)) => match (binary.modified(), source.modified()) {
            (Ok(binary), Ok(source)) => binary < source,
            _ => true,
        },
        _ => true,
    };
    if stale {
        let flags = Command::new("pkg-config")
            .args([
                "--cflags",
                "--libs",
                "libavformat",
                "libavcodec",
                "libavutil",
            ])
            .output()
            .expect("pkg-config is required to build the FFmpeg oracle");
        assert!(
            flags.status.success(),
            "pkg-config failed; install the FFmpeg development headers"
        );
        let flags = String::from_utf8_lossy(&flags.stdout);
        let mut command = Command::new("cc");
        command
            .arg("-O2")
            .arg("-Wall")
            .arg("-Wextra")
            .arg("-o")
            .arg(&output)
            .arg(&source);
        for flag in flags.split_whitespace() {
            command.arg(flag);
        }
        let status = command
            .status()
            .expect("cc is required for the FFmpeg oracle");
        assert!(status.success(), "could not build the FFmpeg oracle");
    }
    output
}

fn fnv1a(rgba: &[u8]) -> u64 {
    let mut hash = 14695981039346656037u64;
    for &byte in rgba {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(1099511628211);
    }
    hash
}

/// One display set in the same text form the C oracle prints.
fn fingerprint(set: &DisplaySet) -> String {
    let mut text = format!("D {} {}", set.pts * 1000, set.rects.len());
    for rect in &set.rects {
        let flags = if rect.forced { 0x40 } else { 0 };
        text.push_str(&format!(
            "\nR {} {} {} {} {} {:016x}",
            rect.x,
            rect.y,
            rect.width,
            rect.height,
            flags,
            fnv1a(&rect.rgba)
        ));
    }
    text
}

/// One demux pass for every PGS stream; the oracle groups sections by index.
fn oracle_lines(file: &Path, streams: &[u32]) -> BTreeMap<u32, Vec<String>> {
    let mut command = Command::new("nice");
    command.arg("-n").arg("10").arg(oracle()).arg(file);
    for stream in streams {
        command.arg(stream.to_string());
    }
    let output = command.output().expect("could not run the FFmpeg oracle");
    assert!(
        output.status.success(),
        "oracle failed for {}: {}",
        file.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).expect("oracle output is UTF-8");
    let mut result: BTreeMap<u32, Vec<String>> = BTreeMap::new();
    let mut stream = None;
    let mut current: Option<String> = None;
    let mut push = |stream: Option<u32>, set: &mut Option<String>| {
        if let (Some(stream), Some(set)) = (stream, set.take()) {
            result.entry(stream).or_default().push(set);
        }
    };
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("#STREAM ") {
            push(stream, &mut current);
            stream = Some(rest.parse().expect("stream index"));
        } else if line.starts_with("D ") {
            push(stream, &mut current);
            current = Some(line.to_string());
        } else if let Some(set) = &mut current {
            set.push('\n');
            set.push_str(line);
        }
    }
    push(stream, &mut current);
    result
}

fn compare_movie(file: &Path) {
    let mut demuxer = MkvDemuxer::open(file).expect("open movie");
    let mut tracks: BTreeMap<u32, (rpv_pgs::Decoder, Vec<String>)> = demuxer
        .streams()
        .iter()
        .filter(|stream| stream.kind == StreamKind::Subtitle && stream.codec == Codec::Pgs)
        .map(|stream| (stream.index, (rpv_pgs::Decoder::new(), Vec::new())))
        .collect();
    assert!(!tracks.is_empty(), "no PGS tracks in {}", file.display());

    while let Some(packet) = demuxer.read_packet().expect("read packet") {
        if let Some((decoder, sets)) = tracks.get_mut(&packet.stream)
            && let Some(set) = decoder.decode_packet(&packet)
        {
            sets.push(fingerprint(&set));
        }
    }

    let indices: Vec<u32> = tracks.keys().copied().collect();
    let expected = oracle_lines(file, &indices);
    for (index, (_, ours)) in &tracks {
        let expected = expected.get(index).cloned().unwrap_or_default();
        if ours != &expected {
            let at = ours
                .iter()
                .zip(&expected)
                .position(|(a, b)| a != b)
                .unwrap_or(ours.len().min(expected.len()));
            panic!(
                "{} stream {} differs at display set {} (ours {}, ffmpeg {}):\n\
                 ours:\n{}\nffmpeg:\n{}",
                file.display(),
                index,
                at,
                ours.len(),
                expected.len(),
                ours.get(at).map(String::as_str).unwrap_or("<none>"),
                expected.get(at).map(String::as_str).unwrap_or("<none>"),
            );
        }
        assert_eq!(ours.len(), expected.len(), "display set count");
    }
    eprintln!(
        "{}: {}",
        file.display(),
        tracks
            .iter()
            .map(|(index, (_, sets))| format!("stream {index}: {} display sets", sets.len()))
            .collect::<Vec<_>>()
            .join(", ")
    );
}

#[test]
#[ignore = "external corpus; see docs/testing-external-corpora.md"]
fn three_real_movies_match_ffmpeg() {
    let filter = std::env::var("RPV_PGS_MOVIE").ok();
    for movie in MOVIES {
        if let Some(needle) = &filter
            && !movie.contains(needle.as_str())
        {
            continue;
        }
        let file = Path::new(movie);
        assert!(file.exists(), "missing test movie {}", file.display());
        compare_movie(file);
    }
}
