//! Shared oracle helpers for the integration tests.
//!
//! The oracle binary is built from `tests/vobsub-oracle.c` against the installed
//! FFmpeg. It prints one `#STREAM`, `D` and `R` block per decoded subtitle, in
//! the same text form the tests build from `rpv-vobsub` output.

#![allow(dead_code)]

use rpv_vobsub::DisplaySet;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Command,
};

pub fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

pub fn oracle() -> PathBuf {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/vobsub-oracle.c");
    let output = workspace().join("target/vobsub-oracle");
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

pub fn fnv1a(rgba: &[u8]) -> u64 {
    let mut hash = 14695981039346656037u64;
    for &byte in rgba {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(1099511628211);
    }
    hash
}

/// One display set in the same text form the C oracle prints.
pub fn fingerprint(set: &DisplaySet, pts_us: i64) -> String {
    let mut text = format!(
        "D {} {} {} {}",
        pts_us,
        set.rects.len(),
        set.start_display_time,
        set.end_display_time
    );
    for rect in &set.rects {
        let flags = if rect.forced { 1 } else { 0 };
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

/// Converts a stream PTS in `time_base` to the microseconds FFmpeg reports.
pub fn pts_us(pts: i64, num: i64, den: i64) -> i64 {
    if den == 0 {
        return 0;
    }
    pts.saturating_mul(num).saturating_mul(1_000_000) / den
}

/// One demux pass for every requested subtitle stream.
pub fn oracle_lines(file: &Path, streams: &[u32]) -> BTreeMap<u32, Vec<String>> {
    if streams.is_empty() {
        return BTreeMap::new();
    }
    let mut command = Command::new("nice");
    command.arg("-n").arg("19").arg(oracle()).arg(file);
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
            stream = rest
                .split_whitespace()
                .next()
                .and_then(|value| value.parse().ok());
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

/// Compares our fingerprints with FFmpeg's, reporting the first difference.
pub fn compare(name: &str, ours: &[String], expected: &[String]) {
    if ours != expected {
        let at = ours
            .iter()
            .zip(expected)
            .position(|(a, b)| a != b)
            .unwrap_or(ours.len().min(expected.len()));
        panic!(
            "{name} differs at display set {at} (ours {}, ffmpeg {}):\n\
             ours:\n{}\nffmpeg:\n{}",
            ours.len(),
            expected.len(),
            ours.get(at).map(String::as_str).unwrap_or("<none>"),
            expected.get(at).map(String::as_str).unwrap_or("<none>"),
        );
    }
    assert_eq!(ours.len(), expected.len(), "{name}: display set count");
}
