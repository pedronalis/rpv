use rpv_bridge::BridgeDemuxer;
use rpv_core::{Demuxer, StreamKind, VideoDecoder};
use rpv_vp9sw::Decoder;
use std::path::{Path, PathBuf};

#[path = "../../../tests/support/video_oracle.rs"]
mod corpus;

fn vectors() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let manifest = include_str!("../../../scripts/conformance.sha256");
    let mut all = Vec::new();
    for directory in ["fate", "libvpx"] {
        let prefix = format!("test-data/conformance/vp9/{directory}/");
        let manifest: String = manifest
            .lines()
            .filter_map(|line| {
                let (hash, path) = line.split_once("  ")?;
                let name = path.strip_prefix(&prefix)?;
                (!name.ends_with("md5sum")).then(|| format!("{hash}  {name}\n"))
            })
            .collect();
        all.extend(
            corpus::verify_corpus(&root.join(&prefix), &manifest).expect("pinned VP9 corpus"),
        );
    }
    assert_eq!(all.len(), 592, "approved VP9 corpus membership");
    all.into_iter()
        .filter(|p| {
            std::env::var("RPV_CONFORMANCE_FILTER").map_or(true, |filter| {
                p.file_name().unwrap().to_string_lossy().contains(&filter)
            })
        })
        .collect()
}

fn frame_limit() -> usize {
    std::env::var("RPV_CONFORMANCE_MAX").map_or(usize::MAX, |value| {
        let limit: usize = value
            .parse()
            .expect("RPV_CONFORMANCE_MAX must be an integer");
        assert!(limit > 0);
        limit
    })
}

/// FFmpeg's VP9 decoder through libavcodec. The CLI muxers drop or rescale
/// frames when the coded size changes mid-stream, so the oracle is a small C
/// program (tests/vp9-oracle.c) that hashes every decoded frame as-is.
fn oracle_bin() -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/vp9-oracle.c");
    let output = root.join("target/vp9-oracle");
    let stale = match (std::fs::metadata(&output), std::fs::metadata(&source)) {
        (Ok(binary), Ok(source)) => match (binary.modified(), source.modified()) {
            (Ok(binary), Ok(source)) => binary < source,
            _ => true,
        },
        _ => true,
    };
    if stale {
        let flags = std::process::Command::new("pkg-config")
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
        let mut command = std::process::Command::new("cc");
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

fn oracle(path: &Path) -> Vec<String> {
    let out = std::process::Command::new("nice")
        .args(["-n", "19"])
        .arg(oracle_bin())
        .arg(path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "oracle failed for {}: {}",
        path.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    let hashes: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| l.rsplit(',').next().unwrap().trim().to_string())
        .collect();
    assert!(!hashes.is_empty(), "oracle produced no frames");
    assert!(
        hashes
            .iter()
            .all(|hash| hash.len() == 32 && hash.bytes().all(|b| b.is_ascii_hexdigit())),
        "invalid oracle hash"
    );
    hashes
}

mod support;
use support::{md5, pack};

#[test]
#[ignore = "all VP9 vectors against the ffmpeg framemd5 oracle"]
fn framemd5() {
    let (mut equal, mut different, mut outside, mut errors) = (0, 0, 0, 0);
    let vectors = vectors();
    assert!(!vectors.is_empty(), "no VP9 vectors selected");
    let expected = vectors.len();
    for path in vectors {
        let want = oracle(&path);
        let decoded: Result<Result<Vec<String>, String>, _> =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut demux = BridgeDemuxer::open(&path).map_err(|e| e.to_string())?;
                let info = demux
                    .streams()
                    .iter()
                    .find(|s| s.kind == StreamKind::Video)
                    .ok_or_else(|| "no video stream".to_string())?
                    .clone();
                let mut dec = Decoder::new();
                if let Ok(t) = std::env::var("RPV_THREADS") {
                    dec.set_threads(t.parse().unwrap_or(1));
                }
                let mut got = Vec::new();
                'packets: while let Some(pkt) = demux.read_packet().map_err(|e| e.to_string())? {
                    if pkt.stream != info.index {
                        continue;
                    }
                    dec.send(&pkt).map_err(|e| e.to_string())?;
                    while let Some(f) = dec.receive().map_err(|e| e.to_string())? {
                        got.push(md5(&pack(&f)));
                        if got.len() >= frame_limit() {
                            break 'packets;
                        }
                    }
                }
                if got.len() < frame_limit() {
                    dec.drain().map_err(|e| e.to_string())?;
                    while let Some(f) = dec.receive().map_err(|e| e.to_string())? {
                        got.push(md5(&pack(&f)));
                        if got.len() >= frame_limit() {
                            break;
                        }
                    }
                }
                Ok(got)
            }));
        let got = match decoded {
            Ok(Ok(got)) => got,
            Ok(Err(e)) => {
                if e.contains("profile") {
                    println!("fora {}: {e}", path.display());
                    outside += 1;
                } else {
                    println!("erro {}: {e}", path.display());
                    errors += 1;
                }
                continue;
            }
            Err(_) => {
                println!("erro {}: panic", path.display());
                errors += 1;
                continue;
            }
        };
        if got == want {
            println!("igual {}: {} quadros", path.display(), got.len());
            equal += 1;
        } else {
            let first = got.iter().zip(&want).position(|(a, b)| a != b);
            println!(
                "diferente {}: {} quadros, primeiro {:?}",
                path.display(),
                got.len(),
                first
            );
            different += 1;
        }
    }
    println!("{equal} iguais, {different} diferentes, {outside} fora, {errors} erros");
    // A sweep that never fails proves nothing: a missing vector or a read
    // error must be a hard failure, and every supported vector must match.
    assert_eq!(errors, 0, "{errors} vectors failed to decode");
    assert_eq!(
        different, 0,
        "{different} supported vectors differ from ffmpeg"
    );
    assert!(
        equal == expected,
        "only {equal} equal vectors, expected {expected}"
    );
}
