//! Shared oracle plumbing for the rpv-dvbsub integration tests.
#![allow(dead_code)]

use rpv_dvbsub::DisplaySet;
use std::{
    path::{Path, PathBuf},
    process::Command,
};

pub fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Builds `target/dvbsub-oracle` from the C source when it is missing or stale.
pub fn oracle() -> PathBuf {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/dvbsub-oracle.c");
    let output = workspace().join("target/dvbsub-oracle");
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

pub fn run(arguments: &[&str]) -> String {
    let output = Command::new("nice")
        .arg("-n")
        .arg("10")
        .arg(oracle())
        .args(arguments)
        .output()
        .expect("could not run the FFmpeg oracle");
    assert!(
        output.status.success(),
        "oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("oracle output is UTF-8")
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
pub fn fingerprint(set: &DisplaySet) -> String {
    let mut text = format!("D {} {}", set.pts, set.rects.len());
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

/// Groups the oracle's `D`/`R` lines into one string per display set.
pub fn expected_lines(text: &str) -> Vec<String> {
    let mut sets = Vec::new();
    let mut current: Option<String> = None;
    for line in text.lines() {
        if line.starts_with("D ") {
            if let Some(set) = current.take() {
                sets.push(set);
            }
            current = Some(line.to_string());
        } else if line.starts_with("R ")
            && let Some(set) = &mut current
        {
            set.push('\n');
            set.push_str(line);
        }
    }
    if let Some(set) = current {
        sets.push(set);
    }
    sets
}

/// Splits an oracle dump into `(pts_us, payload)` pairs.
pub fn dump_packets(text: &str) -> Vec<(i64, Vec<u8>)> {
    let mut packets = Vec::new();
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("P ") else {
            continue;
        };
        let mut fields = rest.splitn(3, ' ');
        let pts = fields
            .next()
            .and_then(|value| value.parse().ok())
            .expect("packet PTS");
        let _size = fields
            .next()
            .and_then(|value| value.parse::<usize>().ok())
            .expect("packet size");
        let payload = fields.next().expect("packet payload");
        let data = (0..payload.len() / 2)
            .map(|index| u8::from_str_radix(&payload[index * 2..index * 2 + 2], 16).expect("hex"))
            .collect();
        packets.push((pts, data));
    }
    packets
}
