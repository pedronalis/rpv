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
    // Extra sample with Xvid user data. It has no FATE reference and FFmpeg
    // changes its decode path under the bit-exact flag, so it is compared
    // against the default CLI oracle in `conformance_xvid_trac` below.
    let extra = ["xvid_vlc_trac7411.h263"];
    let mut files = 0;
    let mut equal = 0;
    let mut total_frames = 0;
    let mut equal_frames = 0;
    for path in entries {
        let name = path.file_name().unwrap().to_string_lossy();
        if name.ends_with(".mp4") || name.contains("sstp") || extra.contains(&name.as_ref()) {
            println!("skip {name}: different codec/profile or extra sample");
            continue;
        }
        if name.contains("reserved-color-tags") {
            // The CLI refuses this stream ("Invalid color space") before the
            // decoder runs, so it has no oracle frames at all.
            println!("skip {name}: oracle rejects the reserved color space");
            continue;
        }
        let (ours, error) = support::decode(&path);
        // The four resolution-change vectors and the packed one are the real
        // FATE tests; FATE runs them with -flags +bitexact.
        let want = support::oracle_hashes(&path, true)
            .unwrap_or_else(|error| panic!("{error}"));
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
        }
    }
    println!("{equal}/{files} files equal, {equal_frames}/{total_frames} frames equal");
    assert!(files >= 6, "expected at least 6 FATE vectors, saw {files}");
    assert_eq!(equal, files, "{} divergent FATE vectors", files - equal);
    assert!(
        equal_frames >= 657,
        "expected at least 657 equal frames, got {equal_frames}"
    );
}

#[test]
#[ignore = "real Xvid AVI, first 3000 frames, reference C FFmpeg framemd5"]
fn conformance_real_avi() {
    let path = Path::new("/media/SSD/Documentarios/The Mark of Cain (2000, Alix Lambert)/The Mark of Cain (2000, Alix Lambert).avi");
    if !path.exists() {
        panic!("missing real XviD sample: {}", path.display());
    }
    let limit = 3000;
    let (ours, error) = support::decode_avi_limit(path, limit);
    let want = support::oracle_hashes_cpu0(path, limit).unwrap_or_else(|error| panic!("{error}"));
    let hashes: Vec<String> = ours
        .iter()
        .map(|frame| support::md5(&support::frame_bytes(frame)))
        .collect();
    let matching = hashes.iter().zip(&want).filter(|(a, b)| a == b).count();
    println!(
        "{}: {} decoded, {} oracle, {matching} equal{}",
        path.file_name().unwrap().to_string_lossy(),
        hashes.len(),
        want.len(),
        error
            .as_deref()
            .map(|error| format!(" ({error})"))
            .unwrap_or_default()
    );
    assert_eq!(want.len(), limit);
    assert_eq!(matching, want.len());
}

#[test]
#[ignore = "extra Xvid sample against the default FFmpeg framemd5 oracle"]
fn conformance_xvid_trac() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let path = root.join("target/fate/mpeg4/xvid_vlc_trac7411.h263");
    let (ours, error) = support::decode(&path);
    let want = support::oracle_hashes(&path, false).unwrap_or_else(|error| panic!("{error}"));
    let hashes: Vec<String> = ours
        .iter()
        .map(|frame| support::md5(&support::frame_bytes(frame)))
        .collect();
    let matching = hashes.iter().zip(&want).filter(|(a, b)| a == b).count();
    println!(
        "xvid_vlc_trac7411.h263: {} decoded, {} oracle, {matching} equal{}",
        hashes.len(),
        want.len(),
        error
            .as_deref()
            .map(|error| format!(" ({error})"))
            .unwrap_or_default()
    );
    assert_eq!(matching, want.len());
    assert!(want.len() >= 20);
}
