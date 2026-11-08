mod support;

use std::path::Path;

#[test]
#[ignore = "external FATE ProRes corpus against the FFmpeg framemd5 oracle"]
fn conformance_framemd5() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let corpus = root.join("target/fate/prores");
    let mut entries: Vec<_> = std::fs::read_dir(&corpus)
        .expect("FATE prores corpus")
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.is_file())
        .collect();
    entries.sort();

    let mut files = 0usize;
    let mut equal = 0usize;
    let mut different = 0usize;
    let mut total_frames = 0usize;
    let mut equal_frames = 0usize;
    for path in entries {
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        let pix_fmt = support::target_pix_fmt(&path);
        let (ours, error) = support::decode(&path);
        let want = support::oracle_hashes(&path, pix_fmt).unwrap_or_else(|error| panic!("{error}"));
        if want.is_empty() {
            panic!("{name}: oracle produced no frames ({} decoded)", ours.len());
        }
        let hashes: Vec<String> = ours
            .iter()
            .map(|frame| support::md5(&support::frame_bytes(frame)))
            .collect();
        // The oracle compares the full coded frame (`-apply_cropping 0`): the
        // transparency vector carries a container crop rectangle that is not
        // part of the ProRes bitstream. Dithering is disabled so the 12-bit to
        // 10-bit range conversion is deterministic, and the untagged fallback
        // vector pins its BT.709 matrix explicitly.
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
        }
    }
    println!("{equal}/{files} files equal, {equal_frames}/{total_frames} frames equal");
    assert!(files >= 8, "expected at least 8 FATE vectors, saw {files}");
    assert_eq!(different, 0, "{different} divergent FATE vectors");
    assert_eq!(equal, files, "{} files not equal", files - equal);
    assert!(
        equal_frames >= 15,
        "expected at least 15 equal frames, got {equal_frames}"
    );
}

#[test]
#[ignore = "generated top-first and bottom-first interlaced fixtures against FFmpeg"]
fn conformance_interlaced_parity() {
    let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    let mut equal = 0;
    for name in ["interlaced-tff.mov", "interlaced-bff.mov"] {
        let path = corpus.join(name);
        let (ours, error) = support::decode(&path);
        let want =
            support::oracle_hashes(&path, "yuv422p10le").unwrap_or_else(|error| panic!("{error}"));
        let hashes: Vec<String> = ours
            .iter()
            .map(|frame| support::md5(&support::frame_bytes(frame)))
            .collect();
        println!("{name}: {} decoded, {} oracle", hashes.len(), want.len());
        assert!(error.is_none(), "{name}: {error:?}");
        assert_eq!(hashes, want, "{name}");
        equal += 1;
    }
    assert_eq!(equal, 2);
}
