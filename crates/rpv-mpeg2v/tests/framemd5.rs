mod support;

use std::path::Path;

#[test]
fn synthetic_frame_matches_reference_bytes() {
    let path = Path::new("tests/data/syn.m2v");
    let frames = support::decode(path);
    assert_eq!(frames.len(), 1);
    let frame = &frames[0];
    assert_eq!((frame.width, frame.height), (64, 64));
    let expected = std::fs::read("tests/data/syn.yuv").unwrap();
    assert_eq!(support::frame_bytes(frame), expected);
}

#[test]
#[ignore = "external FATE MPEG-2 corpus against the FFmpeg framemd5 oracle"]
fn conformance_framemd5() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    conformance_from(&root.join("target/fate/mpeg2"));
}

fn conformance_from(corpus: &Path) {
    let mut files = 0;
    let mut equal = 0;
    let mut frames = 0;
    let mut mismatched = Vec::new();
    let mut entries: Vec<_> = std::fs::read_dir(corpus)
        .expect("FATE mpeg2 corpus")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file())
        .collect();
    entries.sort();
    let manifest: Vec<_> = include_str!("data/fate-manifest.tsv")
        .lines()
        .filter(|row| !row.starts_with('#'))
        .map(|row| {
            let fields: Vec<_> = row.split_whitespace().collect();
            (fields[0], fields[1], fields[2].parse::<usize>().unwrap())
        })
        .collect();
    assert_eq!(entries.len(), manifest.len(), "incomplete FATE corpus");
    for (path, &(name, digest, expected_frames)) in entries.into_iter().zip(&manifest) {
        assert_eq!(path.file_name().unwrap().to_str().unwrap(), name);
        support::verify_digest(&path, digest);
        let ours = support::decode(&path);
        let want = support::oracle_hashes(&path);
        assert_eq!(ours.len(), expected_frames, "decoded frame count");
        assert_eq!(want.len(), expected_frames, "oracle frame count");
        files += 1;
        let hashes: Vec<String> = ours
            .iter()
            .map(|f| support::md5(&support::frame_bytes(f)))
            .collect();
        let matching = hashes.iter().zip(&want).filter(|(a, b)| a == b).count();
        frames += hashes.len();
        if hashes == want {
            equal += 1;
            println!("equal {}: {} frames", path.display(), hashes.len());
        } else {
            println!(
                "different {}: {} frames, {} hashes equal, oracle {} frames",
                path.display(),
                hashes.len(),
                matching,
                want.len()
            );
            mismatched.push(path);
        }
    }
    println!(
        "{equal}/{files} files equal, {frames} decoded frames, {} different",
        mismatched.len()
    );
    assert_eq!(files, 9);
    assert_eq!(frames, 444);
    assert!(mismatched.is_empty(), "different frames: {mismatched:?}");
}

#[test]
#[ignore = "external 60 s interlaced sample; see docs/testing-external-corpora.md"]
fn generated_interlaced_60s() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/il60.m2v");
    assert!(
        path.is_file(),
        "missing external sample: {}",
        path.display()
    );
    support::verify_digest(
        &path,
        "b88010477c9554909dbea35612c738ec7d3756c10020174d225b6e6d6ba5df91",
    );
    let ours = support::decode(&path);
    let want = support::oracle_hashes(&path);
    let hashes: Vec<String> = ours
        .iter()
        .map(|f| support::md5(&support::frame_bytes(f)))
        .collect();
    let matching = hashes.iter().zip(&want).filter(|(a, b)| a == b).count();
    println!(
        "{}: {} frames, {matching} equal, oracle {} frames",
        path.display(),
        hashes.len(),
        want.len()
    );
    assert_eq!(hashes.len(), 1501);
    assert_eq!(hashes.len(), want.len());
    assert_eq!(hashes, want);
}

#[test]
fn external_corpus_cannot_be_empty() {
    let folder = std::env::temp_dir().join(format!("rpv-mpeg2-empty-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let rejected = std::panic::catch_unwind(|| conformance_from(&folder)).is_err();
    std::fs::remove_dir_all(&folder).unwrap();
    assert!(rejected, "empty corpus was accepted");
}

#[test]
fn oracle_cannot_accept_a_failed_decoder_process() {
    let missing = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/absent.m2v");
    assert!(std::panic::catch_unwind(|| support::oracle_hashes(&missing)).is_err());
}

#[test]
fn external_corpus_rejects_nine_substituted_files() {
    let folder = std::env::temp_dir().join(format!("rpv-mpeg2-replaced-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    for row in include_str!("data/fate-manifest.tsv")
        .lines()
        .filter(|s| !s.starts_with('#'))
    {
        let name = row.split_whitespace().next().unwrap();
        std::fs::write(folder.join(name), include_bytes!("data/syn.m2v")).unwrap();
    }
    let rejected = std::panic::catch_unwind(|| conformance_from(&folder)).is_err();
    std::fs::remove_dir_all(&folder).unwrap();
    assert!(rejected, "nine substituted FATE files were accepted");
}

#[test]
fn generated_mpeg1_sequence_matches_ffmpeg_bytes() {
    let frames = support::decode(Path::new("tests/data/tiny.m1v"));
    assert_eq!(frames.len(), 4);
    let pixels: Vec<_> = frames.iter().flat_map(support::frame_bytes).collect();
    assert_eq!(pixels.len(), include_bytes!("data/tiny-mpeg1.yuv").len());
    for (i, (a, b)) in pixels
        .iter()
        .zip(include_bytes!("data/tiny-mpeg1.yuv"))
        .enumerate()
    {
        assert_eq!(a, b, "MPEG-1 pixel {i}");
    }
}

#[test]
fn tall_sequence_slice_extensions_match_ffmpeg_bytes() {
    let frames = support::decode(Path::new("tests/data/tall.m2v"));
    assert_eq!(frames.len(), 1);
    assert_eq!((frames[0].width, frames[0].height), (16, 2816));
    let pixels = support::frame_bytes(&frames[0]);
    assert_eq!(pixels.len(), include_bytes!("data/tall.yuv").len());
    for (i, (a, b)) in pixels
        .iter()
        .zip(include_bytes!("data/tall.yuv"))
        .enumerate()
    {
        assert_eq!(a, b, "tall MPEG-2 pixel {i}");
    }
}
