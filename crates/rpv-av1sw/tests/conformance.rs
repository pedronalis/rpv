use rpv_av1sw::Decoder;
use rpv_bridge::BridgeDemuxer;
use rpv_core::{Demuxer, StreamKind, VideoDecoder};
use std::path::{Path, PathBuf};

#[path = "../../../tests/support/video_oracle.rs"]
mod corpus;
#[path = "../../rpv-vp9sw/tests/support/mod.rs"]
mod support;
use support::{md5, pack};

fn vectors() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let manifest = include_str!("../../../scripts/conformance.sha256");
    let mut all = Vec::new();
    for directory in ["fate", "libaom"] {
        let prefix = format!("test-data/conformance/av1/{directory}/");
        let manifest: String = manifest
            .lines()
            .filter_map(|line| {
                let (hash, path) = line.split_once("  ")?;
                let name = path.strip_prefix(&prefix)?;
                Some(format!("{hash}  {name}\n"))
            })
            .collect();
        all.extend(
            corpus::verify_corpus(&root.join(&prefix), &manifest).expect("pinned AV1 corpus"),
        );
    }
    assert_eq!(all.len(), 255, "approved AV1 corpus membership");
    // Locally encoded clips for formats and tools the pinned corpus lacks;
    // they are compared against the same oracle but are not part of it.
    if let Ok(dir) = std::env::var("RPV_AV1SW_EXTRA") {
        let mut extra: Vec<PathBuf> = std::fs::read_dir(dir)
            .expect("RPV_AV1SW_EXTRA directory")
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "ivf"))
            .collect();
        extra.sort();
        all.extend(extra);
    }
    all.into_iter()
        .filter(|p| {
            std::env::var("RPV_CONFORMANCE_FILTER").map_or(true, |filter| {
                p.file_name().unwrap().to_string_lossy().contains(&filter)
            })
        })
        .collect()
}

/// The system FFmpeg (8.1.3, libdav1d). Never the linuxbrew build in PATH.
/// `-noautoscale` and passthrough timing keep every decoded frame at its own
/// size and count, so resize and spatial-layer vectors are hashed as decoded.
fn oracle(path: &Path) -> Result<Vec<String>, String> {
    let out = std::process::Command::new("/usr/bin/ffmpeg")
        .args([
            "-v", "error", "-nostdin", "-threads", "2", "-c:v", "libdav1d", "-i",
        ])
        .arg(path)
        .args([
            "-map",
            "0:v:0",
            "-noautoscale",
            "-fps_mode",
            "passthrough",
            "-f",
            "framemd5",
            "-",
        ])
        .output()
        .map_err(|e| e.to_string())?;
    corpus::parse_framemd5(out)
}

/// `RPV_AV1SW_THREADS` (default 1; 0 is the available parallelism).
fn threads() -> usize {
    std::env::var("RPV_AV1SW_THREADS").map_or(1, |v| {
        v.parse().expect("RPV_AV1SW_THREADS must be an integer")
    })
}

fn decode(path: &Path) -> Result<Vec<String>, String> {
    let mut demux = BridgeDemuxer::open(path).map_err(|e| e.to_string())?;
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .ok_or_else(|| "no video stream".to_string())?
        .clone();
    let mut dec = Decoder::new(&info).map_err(|e| format!("{e:?}"))?;
    dec.set_threads(threads());
    let mut got = Vec::new();
    while let Some(pkt) = demux.read_packet().map_err(|e| e.to_string())? {
        if pkt.stream != info.index {
            continue;
        }
        dec.send(&pkt).map_err(|e| format!("{e:?}"))?;
        while let Some(f) = dec.receive().map_err(|e| format!("{e:?}"))? {
            got.push(md5(&pack(&f)));
        }
    }
    dec.drain().map_err(|e| format!("{e:?}"))?;
    while let Some(f) = dec.receive().map_err(|e| format!("{e:?}"))? {
        got.push(md5(&pack(&f)));
    }
    Ok(got)
}

/// Every pinned AV1 vector against the libdav1d framemd5 oracle. Vectors
/// using tools a later step implements are reported nominally as "fora"
/// (Unsupported); any other failure, panic or differing frame fails the run.
/// `RPV_AV1SW_REQUIRE_EQUAL=N` additionally requires at least N equal vectors.
#[test]
#[ignore = "external AV1 corpus and /usr/bin/ffmpeg; see docs/testing-external-corpora.md"]
fn framemd5() {
    let (mut equal, mut frames, mut different, mut outside, mut errors) = (0, 0, 0, 0, 0);
    let vectors = vectors();
    assert!(!vectors.is_empty(), "no AV1 vectors selected");
    for path in vectors {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let want = match oracle(&path) {
            Ok(v) => v,
            Err(e) => {
                println!("erro {name}: oracle {e}");
                errors += 1;
                continue;
            }
        };
        let got = match std::panic::catch_unwind(|| decode(&path)) {
            Ok(Ok(got)) => got,
            Ok(Err(e)) if e.starts_with("Unsupported") => {
                println!("fora {name}: {e}");
                outside += 1;
                continue;
            }
            Ok(Err(e)) => {
                println!("erro {name}: {e}");
                errors += 1;
                continue;
            }
            Err(_) => {
                println!("erro {name}: panic");
                errors += 1;
                continue;
            }
        };
        if got == want {
            println!("igual {name}: {} quadros", got.len());
            equal += 1;
            frames += got.len();
        } else {
            let first = got.iter().zip(&want).position(|(a, b)| a != b);
            println!(
                "diferente {name}: {} de {} quadros, primeiro diferente {first:?}",
                got.len(),
                want.len()
            );
            different += 1;
        }
    }
    println!(
        "{equal} iguais ({frames} quadros), {different} diferentes, {outside} fora, {errors} erros"
    );
    assert_eq!(errors, 0, "{errors} vectors failed");
    assert_eq!(different, 0, "{different} vectors differ from libdav1d");
    if let Ok(n) = std::env::var("RPV_AV1SW_REQUIRE_EQUAL") {
        let n: usize = n
            .parse()
            .expect("RPV_AV1SW_REQUIRE_EQUAL must be an integer");
        assert!(equal >= n, "only {equal} equal vectors, required {n}");
    }
}
