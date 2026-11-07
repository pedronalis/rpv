//! Compares every FATE WebVTT sample (and the same cues remuxed into WebM) with FFmpeg.
//!
//! The oracle is `ffmpeg -i X -f ass -`: FFmpeg's own WebVTT demuxer and decoder produce one
//! `Dialogue:` line per cue. Count, start/end (ASS centiseconds, rounded) and the text with all
//! markup and override tags removed must match our parser cue by cue.
//!
//! The samples live in `target/fate/sub/` (downloaded from the FATE suite, read-only use) and the
//! test skips cleanly when they are absent.

use rpv_ass::{EventKind, LineBreak, Span, parse_script, parse_text};
use rpv_core::{Codec, Demuxer, StreamKind};
use rpv_mkv::MkvDemuxer;
use rpv_webvtt::{Cue, parse_codec_private, parse_file, parse_webm_cue};
use std::{
    path::{Path, PathBuf},
    process::Command,
};

const SAMPLES: [&str; 7] = [
    "WebVTT_capability_tester.vtt",
    "WebVTT_extended_tester.vtt",
    "WebVTT_timestamp_map.vtt",
    "WebVTT_timestamp_map_block.vtt",
    "WebVTT_timestamp_map_invalid.vtt",
    "WebVTT_timestamp_map_nolocal.vtt",
    "WebVTT_timestamp_map_range.vtt",
];

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn ffmpeg_bin() -> std::ffi::OsString {
    std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| "ffmpeg".into())
}

fn sample_dir() -> PathBuf {
    workspace().join("target/fate/sub")
}

/// FFmpeg's demuxer drops every cue of a file whose `X-TIMESTAMP-MAP` sits in a block of its own.
/// Feeding it the same map on the header line (which the format also allows) gives its decoder the
/// untouched cues, so the oracle still measures cue count, times and text.
fn oracle_path(path: &Path) -> PathBuf {
    let Ok(text) = std::fs::read_to_string(path) else {
        return path.to_path_buf();
    };
    let Some(block) = text.find("\n\nX-TIMESTAMP-MAP=") else {
        return path.to_path_buf();
    };
    let rest = &text[block + 2..];
    let Some(end) = rest.find("\n\n") else {
        return path.to_path_buf();
    };
    let map = &rest[..end];
    let cues = &rest[end + 2..];
    let signature = text.lines().next().unwrap_or("WEBVTT");
    let dir = workspace().join("target/webvtt");
    let _ = std::fs::create_dir_all(&dir);
    let output = dir.join(format!(
        "oracle-{}.vtt",
        path.file_name().unwrap().to_string_lossy()
    ));
    std::fs::write(&output, format!("{signature}\n{map}\n\n{cues}")).expect("target is writable");
    output
}

fn ffmpeg_events(path: &Path) -> Vec<(u64, u64, String)> {
    let path = &oracle_path(path);
    let output = Command::new("nice")
        .args(["-n", "19"])
        .arg(ffmpeg_bin())
        .args(["-hide_banner", "-loglevel", "error", "-threads", "2", "-i"])
        .arg(path)
        .args(["-f", "ass", "-"])
        .output()
        .expect("ffmpeg is required as the oracle");
    assert!(
        output.status.success(),
        "ffmpeg failed for {}: {}",
        path.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    let script = parse_script(&String::from_utf8_lossy(&output.stdout));
    script
        .events
        .iter()
        .filter(|event| event.kind == EventKind::Dialogue)
        .map(|event| {
            (
                u64::from(event.start_cs),
                u64::from(event.end_cs),
                ass_text(&event.text),
            )
        })
        .collect()
}

fn ass_text(raw: &str) -> String {
    let mut out = String::new();
    for span in parse_text(raw) {
        match span {
            Span::Text(text) => out.push_str(&text),
            Span::Break(LineBreak::Hard | LineBreak::Soft) => out.push('\n'),
            Span::HardSpace => out.push('\u{a0}'),
            Span::Tags(_) => (),
        }
    }
    out.replace('\u{2060}', "")
}

fn compare(cues: &[Cue], expected: &[(u64, u64, String)], what: &str) {
    assert_eq!(cues.len(), expected.len(), "{what}: cue count");
    for (index, (cue, (start, end, text))) in cues.iter().zip(expected).enumerate() {
        assert_eq!(
            (cue.start_ms + 5) / 10,
            *start,
            "{what}: cue {index} start (ours {} ms, ffmpeg {start} cs)",
            cue.start_ms
        );
        assert_eq!(
            (cue.end_ms + 5) / 10,
            *end,
            "{what}: cue {index} end (ours {} ms, ffmpeg {end} cs)",
            cue.end_ms
        );
        assert_eq!(
            cue.plain_text(),
            *text,
            "{what}: cue {index} text\nours:  {:?}\nffmpeg:{:?}",
            cue.plain_text(),
            text
        );
    }
}

fn remux(source: &Path, name: &str) -> PathBuf {
    let source = &oracle_path(source);
    let dir = workspace().join("target/webvtt");
    std::fs::create_dir_all(&dir).expect("target is writable");
    let output = dir.join(format!("{name}.webm"));
    let status = Command::new("nice")
        .args(["-n", "19"])
        .arg(ffmpeg_bin())
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-threads",
            "2",
            "-y",
            "-i",
        ])
        .arg(source)
        .args(["-c:s", "webvtt", "-f", "webm"])
        .arg(&output)
        .status()
        .expect("ffmpeg is required for the Matroska probe");
    assert!(status.success(), "could not remux {}", source.display());
    output
}

fn mkv_cues(path: &Path) -> Vec<Cue> {
    let mut demuxer = MkvDemuxer::open(path).expect("WebM opens");
    let stream = demuxer
        .streams()
        .iter()
        .find(|stream| stream.kind == StreamKind::Subtitle && stream.codec == Codec::WebVtt)
        .expect("WebM has a WebVTT track");
    let index = stream.index;
    let _global = parse_codec_private(&stream.extradata).expect("CodecPrivate parses");
    let mut cues = vec![];
    while let Some(packet) = demuxer.read_packet().expect("packet reads") {
        if packet.stream != index {
            continue;
        }
        let start = packet.pts.unwrap_or(0).max(0) as u64;
        let end = start + packet.duration.unwrap_or(0).max(0) as u64;
        cues.push(parse_webm_cue(&packet.data, start, end));
    }
    cues
}

#[test]
#[ignore = "external corpus; see docs/testing-external-corpora.md"]
fn fate_samples_match_ffmpeg_and_survive_a_webm_round_trip() {
    let dir = sample_dir();
    if !dir.is_dir() {
        eprintln!("skipping: FATE subtitle samples are not in target/fate/sub");
        return;
    }
    let samples: Vec<PathBuf> = SAMPLES
        .iter()
        .map(|name| dir.join(name))
        .filter(|path| path.is_file())
        .collect();
    if samples.is_empty() {
        eprintln!("skipping: no WebVTT sample present");
        return;
    }
    let mut total = 0usize;
    for path in &samples {
        let document = parse_file(path).expect("WebVTT parses");
        let expected = ffmpeg_events(path);
        compare(
            &document.cues,
            &expected,
            &path.file_name().unwrap().to_string_lossy(),
        );
        total += document.cues.len();
        eprintln!(
            "{}: {} cues, {} regions, {} styles, {} notes",
            path.file_name().unwrap().to_string_lossy(),
            document.cues.len(),
            document.regions.len(),
            document.styles.len(),
            document.notes.len()
        );

        let webm = remux(path, path.file_stem().unwrap().to_str().unwrap());
        let remuxed = ffmpeg_events(&webm);
        let cues = mkv_cues(&webm);
        compare(
            &cues,
            &remuxed,
            &format!("{} (WebM)", path.file_name().unwrap().to_string_lossy()),
        );
    }
    assert!(total > 0, "the samples must produce cues");
    eprintln!("total: {total} cues equal to FFmpeg");
}
