//! Shared validation for opt-in video conformance tests; no player dependency.
#![allow(dead_code)]
use std::{
    path::{Path, PathBuf},
    process::{Command, Output},
};

pub fn parse_framemd5(out: Output) -> Result<Vec<String>, String> {
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned());
    }
    let mut hashes = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
    {
        let hash = line.rsplit(',').next().unwrap_or("").trim();
        if hash.len() != 32 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("invalid framemd5 record".into());
        }
        hashes.push(hash.to_owned());
    }
    if hashes.is_empty() {
        return Err("oracle returned no frames".into());
    }
    Ok(hashes)
}

pub fn verify_corpus(root: &Path, manifest: &str) -> Result<Vec<PathBuf>, String> {
    let mut files = Vec::new();
    for line in manifest.lines().filter(|line| !line.is_empty()) {
        let (want, name) = line.split_once("  ").ok_or("invalid corpus manifest")?;
        if want.len() != 64
            || !want.bytes().all(|b| b.is_ascii_hexdigit())
            || Path::new(name).components().count() != 1
            || name == ".."
        {
            return Err("invalid corpus identity".into());
        }
        let path = root.join(name);
        // GNU coreutils escapes Windows backslashes by prefixing the checksum
        // with a backslash. --zero keeps it literal.
        let mut checksum = Command::new(if cfg!(windows) {
            "sha256sum"
        } else {
            "/usr/bin/sha256sum"
        });
        #[cfg(windows)]
        checksum.arg("--zero");
        let out = checksum.arg(&path).output().map_err(|e| e.to_string())?;
        if !out.status.success()
            || String::from_utf8_lossy(&out.stdout)
                .split_whitespace()
                .next()
                != Some(want)
        {
            return Err(format!("corpus missing or changed: {}", path.display()));
        }
        files.push(path);
    }
    if files.is_empty() {
        return Err("empty corpus manifest".into());
    }
    Ok(files)
}

#[cfg(unix)]
#[test]
fn failed_or_empty_oracles_cannot_pass_with_partial_stdout() {
    for (text, code) in [
        ("#format: frame checksums", 1),
        ("0,0,0,1,1,0123456789abcdef0123456789abcdef", 1),
        ("#format: frame checksums", 0),
    ] {
        let out = Command::new("/bin/sh")
            .args([
                "-c",
                "printf '%s\\n' \"$1\"; exit \"$2\"",
                "oracle",
                text,
                &code.to_string(),
            ])
            .output()
            .unwrap();
        assert!(
            parse_framemd5(out).is_err(),
            "accepted exit={code}, stdout={text}"
        );
    }
}

#[test]
fn corpus_substitution_is_rejected_before_decoding() {
    let root = std::env::temp_dir().join(format!(
        "rpv-video-corpus-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("a"), b"abc").unwrap();
    let manifest = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  a\n";
    assert_eq!(verify_corpus(&root, manifest).unwrap().len(), 1);
    std::fs::write(root.join("a"), b"substituted").unwrap();
    assert!(verify_corpus(&root, manifest).is_err());
    assert!(verify_corpus(&root, "").is_err());
    std::fs::remove_dir_all(root).unwrap();
}
