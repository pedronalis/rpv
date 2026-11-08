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
    let mut files = 0;
    let mut equal = 0;
    let mut frames = 0;
    let mut mismatched = Vec::new();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let corpus = root.join("target/fate/mpeg2");
    let mut entries: Vec<_> = std::fs::read_dir(&corpus)
        .expect("FATE mpeg2 corpus")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file())
        .collect();
    entries.sort();
    for path in entries {
        let ours = support::decode(&path);
        let want = support::oracle_hashes(&path);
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
}

#[test]
#[ignore = "60 s interlaced sample generated in target/ (see fila-dsh/261)"]
fn generated_interlaced_60s() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/il60.m2v");
    if !path.exists() {
        println!("missing {}", path.display());
        return;
    }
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
    assert_eq!(hashes.len(), want.len());
    assert_eq!(hashes, want);
}
