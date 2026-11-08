//! Bit-exact framemd5 sweep against the installed FFmpeg CLI.
//!
//! The FATE corpus lives in `target/fate/mpeg4` (rsync from
//! `rsync://fate-suite.ffmpeg.org/fate-suite/mpeg4/`). The feature vectors in
//! `target/281` are generated here when missing, with the exact commands below,
//! so the sweep is reproducible:
//!
//! ```text
//! ffmpeg -f lavfi -i testsrc2=size=352x288:rate=25 -frames:v 30 \
//!   -c:v mpeg4 -flags +qpel -bf 2 -q:v 3 -g 12 qpel.avi
//! ffmpeg -f lavfi -i testsrc2=size=352x288:rate=25 -frames:v 30 \
//!   -c:v mpeg4 -flags +ildct+ilme -top 1 -bf 2 -q:v 3 -g 12 interlaced.avi
//! ffmpeg -f lavfi -i testsrc2=size=352x288:rate=25 -frames:v 30 \
//!   -c:v mpeg4 -flags +qpel+ildct+ilme -top 1 -bf 2 -q:v 3 -g 12 qpel_il.avi
//! ffmpeg -f lavfi -i testsrc2=size=352x288:rate=25 -frames:v 30 \
//!   -c:v mpeg4 -data_partitioning 1 -bf 2 -q:v 3 -g 12 dp.avi
//! ffmpeg -f lavfi -i testsrc2=size=176x144:rate=25 -frames:v 30 \
//!   -c:v h263 -q:v 3 -g 12 h263.avi
//! ffmpeg -f lavfi -i testsrc2=size=352x288:rate=25 -frames:v 30 \
//!   -c:v h263p -q:v 3 -g 12 h263p.avi
//! ffmpeg -f lavfi -i testsrc2=size=352x288:rate=25 -frames:v 30 \
//!   -c:v libxvid -gmc 1 -bf 2 -q:v 3 -g 12 gmc.avi
//! ```

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;

use rpv_core::VideoFrame;

const VECTORS: [(&str, &[&str]); 7] = [
    (
        "qpel.avi",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=352x288:rate=25",
            "-frames:v",
            "30",
            "-c:v",
            "mpeg4",
            "-flags",
            "+qpel",
            "-bf",
            "2",
            "-q:v",
            "3",
            "-g",
            "12",
        ],
    ),
    (
        "interlaced.avi",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=352x288:rate=25",
            "-frames:v",
            "30",
            "-c:v",
            "mpeg4",
            "-flags",
            "+ildct+ilme",
            "-top",
            "1",
            "-bf",
            "2",
            "-q:v",
            "3",
            "-g",
            "12",
        ],
    ),
    (
        "qpel_il.avi",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=352x288:rate=25",
            "-frames:v",
            "30",
            "-c:v",
            "mpeg4",
            "-flags",
            "+qpel+ildct+ilme",
            "-top",
            "1",
            "-bf",
            "2",
            "-q:v",
            "3",
            "-g",
            "12",
        ],
    ),
    (
        "dp.avi",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=352x288:rate=25",
            "-frames:v",
            "30",
            "-c:v",
            "mpeg4",
            "-data_partitioning",
            "1",
            "-bf",
            "2",
            "-q:v",
            "3",
            "-g",
            "12",
        ],
    ),
    (
        "h263.avi",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=176x144:rate=25",
            "-frames:v",
            "30",
            "-c:v",
            "h263",
            "-q:v",
            "3",
            "-g",
            "12",
        ],
    ),
    (
        "h263p.avi",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=352x288:rate=30000/1001",
            "-frames:v",
            "30",
            "-c:v",
            "h263p",
            "-threads",
            "1",
            "-q:v",
            "3",
            "-g",
            "12",
        ],
    ),
    (
        "gmc.avi",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=352x288:rate=25",
            "-frames:v",
            "30",
            "-c:v",
            "libxvid",
            "-gmc",
            "1",
            "-bf",
            "2",
            "-q:v",
            "3",
            "-g",
            "12",
        ],
    ),
];

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn checked_vectors(dir: &Path) -> Result<Vec<PathBuf>, String> {
    support::oracle::verify_corpus(dir, include_str!("data/feature-manifest.sha256"))
}
fn vectors() -> Vec<PathBuf> {
    static FILES: std::sync::OnceLock<Vec<PathBuf>> = std::sync::OnceLock::new();
    FILES.get_or_init(generate_vectors).clone()
}

fn generate_vectors() -> Vec<PathBuf> {
    let dir = root().join("target/281");
    std::fs::create_dir_all(&dir).expect("create target/281");
    for (name, args) in VECTORS {
        let path = dir.join(name);
        if !path.exists() {
            let status = Command::new("nice")
                .args([
                    "-n",
                    "19",
                    "/usr/bin/ffmpeg",
                    "-y",
                    "-hide_banner",
                    "-loglevel",
                    "error",
                ])
                .args(args)
                .arg(&path)
                .status()
                .unwrap_or_else(|error| panic!("generate {}: {error}", path.display()));
            assert!(
                status.success(),
                "ffmpeg failed to generate {}",
                path.display()
            );
        }
    }
    checked_vectors(&dir).expect("feature corpus identity")
}

fn compare(path: &Path) -> (usize, usize, usize) {
    let (ours, error) = support::decode(path);
    let want = support::oracle_hashes(path, true)
        .unwrap_or_else(|error| panic!("oracle for {}: {error}", path.display()));
    let hashes: Vec<String> = ours
        .iter()
        .map(|frame: &VideoFrame| support::md5(&support::frame_bytes(frame)))
        .collect();
    let matching = hashes.iter().zip(&want).filter(|(a, b)| a == b).count();
    let total = hashes.len().max(want.len());
    let name = path.file_name().unwrap().to_string_lossy();
    let exact = hashes == want && error.is_none() && !want.is_empty();
    if exact {
        println!("igual {name}: {} frames", hashes.len());
    } else {
        println!(
            "diferente {name}: {} decoded, {} oracle, {} equal{}",
            hashes.len(),
            want.len(),
            matching,
            error
                .as_deref()
                .map(|error| format!(" ({error})"))
                .unwrap_or_default()
        );
    }
    (usize::from(exact), total - matching, total)
}

#[test]
#[ignore = "external FFmpeg corpus; run with --ignored"]
fn conformance_mpeg4_sweep() {
    let mut files = 0;
    let mut igual = 0;
    let mut diferente = 0;
    let mut frames = 0;
    let mut frames_igual = 0;

    let fate = root().join("target/fate/mpeg4");
    let mut fate_entries: Vec<_> =
        support::oracle::verify_corpus(&fate, include_str!("data/fate-manifest.sha256"))
            .expect("pinned FATE corpus")
            .into_iter()
            .filter(|path| {
                let name = path.file_name().unwrap().to_string_lossy();
                !name.ends_with(".mp4")
                    && !name.contains("sstp")
                    && !name.contains("reserved-color-tags")
                    && name.as_ref() != "xvid_vlc_trac7411.h263"
            })
            .collect();
    fate_entries.sort();
    assert!(
        fate_entries.len() >= 6,
        "expected the 6 MPEG-4 FATE vectors in {}, saw {}",
        fate.display(),
        fate_entries.len()
    );
    for path in fate_entries.into_iter().chain(vectors()) {
        files += 1;
        let (file_equal, bad, total) = compare(&path);
        igual += file_equal;
        diferente += bad;
        frames += total;
        frames_igual += total - bad;
    }
    println!("{igual}/{files} files igual, {frames_igual}/{frames} frames igual");
    assert_eq!(diferente, 0, "{diferente} divergent frames");
    assert_eq!(igual, files, "{} divergent files", files - igual);
    assert!(files >= 13, "expected at least 13 vectors, saw {files}");
    assert!(
        frames_igual >= 865,
        "expected at least 865 equal frames, got {frames_igual}"
    );
}

#[test]
#[ignore = "external feature corpus substitution regression"]
fn replacing_feature_vectors_with_qpel_is_rejected_before_decode() {
    let files = vectors();
    let temp = std::env::temp_dir().join(format!("rpv-mpeg4-features-{}", std::process::id()));
    std::fs::create_dir_all(&temp).unwrap();
    for file in &files {
        std::fs::copy(file, temp.join(file.file_name().unwrap())).unwrap();
    }
    std::fs::copy(temp.join("qpel.avi"), temp.join("h263.avi")).unwrap();
    let checked = checked_vectors(&temp);
    std::fs::remove_dir_all(temp).unwrap();
    assert!(checked.is_err(), "accepted qpel substituted for H.263");
}
