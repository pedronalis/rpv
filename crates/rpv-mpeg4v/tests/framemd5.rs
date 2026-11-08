mod support;

use std::path::Path;

#[test]
#[ignore = "external FATE MPEG-4 corpus against the FFmpeg framemd5 oracle"]
fn conformance_framemd5() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let corpus = root.join("target/fate/mpeg4");
    let mut entries: Vec<_> = std::fs::read_dir(&corpus)
        .expect("FATE mpeg4 corpus")
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.is_file())
        .collect();
    entries.sort();
    // Known divergence, tracked in the task report: rare single-pixel
    // differences in the bottom macroblock row of the 400x300 vector.
    let expected_divergent = ["resize_up-down.h263"];
    let mut unexpected = 0;
    let mut files = 0;
    let mut equal = 0;
    let mut total_frames = 0;
    let mut equal_frames = 0;
    for path in entries {
        let name = path.file_name().unwrap().to_string_lossy();
        if name.ends_with(".mp4") || name.contains("sstp") {
            println!("skip {name}: different codec/profile");
            continue;
        }
        let (ours, error) = support::decode(&path);
        let want = support::oracle_hashes(&path);
        if want.is_empty() {
            println!(
                "skip {name}: oracle produced no frames ({} decoded)",
                ours.len()
            );
            continue;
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
            println!("equal {name}: {} frames", hashes.len());
        } else {
            println!(
                "different {name}: {} decoded, {} oracle, {} equal{}",
                hashes.len(),
                want.len(),
                matching,
                error
                    .as_deref()
                    .map(|error| format!(" ({error})"))
                    .unwrap_or_default()
            );
            if !expected_divergent.contains(&name.as_ref()) {
                unexpected += 1;
            }
        }
    }
    println!("{equal}/{files} files equal, {equal_frames}/{total_frames} frames equal");
    assert_eq!(unexpected, 0, "{unexpected} unexpected divergent vectors");
}
