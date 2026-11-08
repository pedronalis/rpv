mod support;

use std::path::Path;

#[test]
#[ignore = "external FATE DNxHD corpus against the FFmpeg framemd5 oracle"]
fn conformance_framemd5() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let corpus = root.join("target/fate/dnxhd");
    let entries =
        support::oracle::verify_corpus(&corpus, include_str!("data/fate-manifest.sha256"))
            .expect("pinned corpus");

    let mut files = 0usize;
    let mut equal = 0usize;
    let mut different = 0usize;
    let mut total_frames = 0usize;
    let mut equal_frames = 0usize;
    for path in entries {
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        let pix_fmt = support::target_pix_fmt(&path);
        let (ours, error) = support::decode(&path);
        let want =
            support::oracle_hashes(&path, &pix_fmt).unwrap_or_else(|error| panic!("{error}"));
        if want.is_empty() {
            panic!("{name}: oracle produced no frames ({} decoded)", ours.len());
        }
        let hashes: Vec<String> = ours
            .iter()
            .map(|frame| support::md5(&support::frame_bytes(frame)))
            .collect();
        let matching = hashes.iter().zip(&want).filter(|(a, b)| a == b).count();
        files += 1;
        total_frames += want.len().max(hashes.len());
        equal_frames += matching;
        if hashes == want {
            equal += 1;
            println!("equal {name} ({pix_fmt}): {} frames", hashes.len());
        } else {
            different += 1;
            println!(
                "different {name} ({pix_fmt}): {} decoded, {} oracle, {} equal{}",
                hashes.len(),
                want.len(),
                matching,
                error
                    .as_deref()
                    .map(|error| format!(" ({error})"))
                    .unwrap_or_default()
            );
            for (index, (a, b)) in hashes.iter().zip(&want).enumerate() {
                if a != b {
                    println!("  first difference at frame {index}: ours {a} want {b}");
                    break;
                }
            }
        }
    }
    println!("{equal}/{files} files equal, {equal_frames}/{total_frames} frames equal");
    assert!(files >= 9, "expected at least 9 FATE vectors, saw {files}");
    assert_eq!(different, 0, "{different} divergent FATE vectors");
    assert_eq!(equal, files, "{} files not equal", files - equal);
    assert!(
        equal_frames >= 32,
        "expected at least 32 equal frames, got {equal_frames}"
    );
}

#[test]
#[ignore = "generated top-first and bottom-first interlaced fixtures against FFmpeg"]
fn conformance_interlaced_parity() {
    let corpus =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/native-video-fixtures/dnxhd");
    let mut equal = 0;
    for name in ["interlaced-tff.mov", "interlaced-bff.mov"] {
        let path = corpus.join(name);
        let (ours, error) = support::decode(&path);
        let want =
            support::oracle_hashes(&path, "yuv422p").unwrap_or_else(|error| panic!("{error}"));
        let hashes: Vec<String> = ours
            .iter()
            .map(|frame| support::md5(&support::frame_bytes(frame)))
            .collect();
        println!("{name}: {} decoded, {} oracle", hashes.len(), want.len());
        assert!(error.is_none(), "{name}: {error:?}");
        assert_eq!(hashes, want, "{name}");
        assert_eq!(hashes.len(), 2, "{name}");
        equal += 1;
    }
    assert_eq!(equal, 2);
}

#[test]
#[ignore = "generated local DNxHR fixtures against the FFmpeg framemd5 oracle"]
fn conformance_local() {
    let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    let external =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/native-video-fixtures/dnxhd");
    let entries: Vec<_> = [
        "dnxhr-lb.mov",
        "dnxhr-sq.mov",
        "dnxhr-hq.mov",
        "dnxhr-hqx.mov",
        "dnxhr-444.mov",
        "dnxhr-444-gbr.mov",
    ]
    .iter()
    .map(|name| corpus.join(name))
    .chain(
        [
            "dnxhd-10bit.mov",
            "interlaced-tff.mov",
            "interlaced-bff.mov",
        ]
        .iter()
        .map(|name| external.join(name)),
    )
    .collect();
    let mut files = 0usize;
    let mut equal = 0usize;
    let mut different = 0usize;
    let mut frames = 0usize;
    for path in entries {
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        let pix_fmt = support::target_pix_fmt(&path);
        let (ours, error) = support::decode(&path);
        let want =
            support::oracle_hashes(&path, &pix_fmt).unwrap_or_else(|error| panic!("{error}"));
        let hashes: Vec<String> = ours
            .iter()
            .map(|frame| support::md5(&support::frame_bytes(frame)))
            .collect();
        files += 1;
        frames += hashes.len();
        if hashes == want {
            equal += 1;
            println!("equal {name} ({pix_fmt}): {} frames", hashes.len());
        } else {
            different += 1;
            println!("different {name} ({pix_fmt}): {error:?}");
        }
    }
    println!("{equal}/{files} local files equal, {frames} frames");
    assert!(files == 9, "expected 9 local fixtures, saw {files}");
    assert_eq!(different, 0, "{different} divergent local fixtures");
    assert_eq!(equal, files);
    assert!(frames >= 17, "expected at least 17 frames, got {frames}");
}
