//! FATE framemd5 conformance for the Theora/VP3 vectors.
//!
//! Every supported vector must match the installed FFmpeg oracle frame for
//! frame. A missing vector or a read error fails with its path instead of
//! being counted as a divergence.

mod support;

use std::path::{Path, PathBuf};

use rpv_core::VideoFrame;

type Decode = fn(&Path) -> (Vec<VideoFrame>, Option<String>);

fn vectors() -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/fate/vp3");
    support::oracle::verify_corpus(&root, include_str!("data/fate-manifest.sha256"))
        .expect("pinned Theora corpus");
    root
}

#[test]
#[ignore = "external FATE Theora/VP3 corpus against the FFmpeg framemd5 oracle"]
fn conformance_framemd5() {
    let root = vectors();
    let corpus: [(&str, Decode); 3] = [
        ("offset_test.ogv", support::decode_ogg),
        ("coeff_level64.mkv", support::decode_mkv),
        ("vp31.avi", support::decode_avi),
    ];
    let mut files = 0;
    let mut frames = 0;
    let mut equal = 0;
    let mut different = 0;
    for (name, decode) in corpus {
        let path = root.join(name);
        assert!(path.exists(), "missing FATE vector {}", path.display());
        let (ours, error) = decode(&path);
        let want = support::oracle_hashes(&path).unwrap_or_else(|error| panic!("{error}"));
        let hashes = support::hashes(&ours);
        let matching = hashes.iter().zip(&want).filter(|(a, b)| a == b).count();
        println!(
            "{name}: {} decoded, {} oracle, {matching} equal{}",
            hashes.len(),
            want.len(),
            error
                .as_deref()
                .map(|error| format!(" ({error})"))
                .unwrap_or_default()
        );
        if hashes.len() != want.len() || matching != want.len() {
            different += 1;
        } else {
            equal += 1;
        }
        files += 1;
        frames += want.len();
    }
    println!("{equal} files equal, {different} different, {frames} frames");
    assert!(files >= 3, "expected at least 3 FATE vectors, saw {files}");
    assert_eq!(different, 0, "{different} divergent FATE vectors");
    assert!(
        frames >= 132,
        "expected at least 132 oracle frames, got {frames}"
    );
}

/// The three vectors cover header parsing, high coefficient levels and long
/// inter-frame runs; decoding them from scratch must produce the same frames.
#[test]
#[ignore = "same corpus, decoder entry point only"]
fn decodes_all_vectors() {
    let root = vectors();
    for (name, decode) in [
        ("offset_test.ogv", support::decode_ogg as Decode),
        ("coeff_level64.mkv", support::decode_mkv as Decode),
        ("vp31.avi", support::decode_avi as Decode),
    ] {
        let path = root.join(name);
        assert!(path.exists(), "missing FATE vector {}", path.display());
        let (frames, error) = decode(&path);
        assert!(frames.len() >= 8, "{name}: only {} frames", frames.len());
        assert!(error.is_none(), "{name}: {error:?}");
    }
}
