//! FATE framemd5 conformance for the VC-1/WMV3 vectors.
//!
//! Every supported vector must match the installed FFmpeg oracle frame for
//! frame. A missing vector or a read error fails with its path instead of
//! being counted as a divergence.

use std::path::{Path, PathBuf};
use std::process::Command;

use rpv_vc1::{
    PictureType, advanced, inter, intra, parse_entry_point, parse_sequence_header,
    split_start_codes,
};

fn vectors() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/fate/vc1")
}

fn md5(data: &[u8]) -> String {
    use std::io::Write;
    let mut child = Command::new("/usr/bin/md5sum")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("md5sum");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(data)
        .expect("write to md5sum");
    let output = child.wait_with_output().expect("md5sum output");
    String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_string()
}

fn oracle_hashes(path: &Path) -> Result<Vec<String>, String> {
    let output = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(path)
        .args(["-f", "framemd5", "-"])
        .output()
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if !output.status.success() {
        return Err(format!("{}: ffmpeg failed", path.display()));
    }
    let mut hashes = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        if let Some(hash) = line.split(',').next_back() {
            hashes.push(hash.trim().to_string());
        }
    }
    Ok(hashes)
}

fn decode_progressive(path: &Path) -> Result<Vec<Vec<u8>>, String> {
    let data = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let pieces = split_start_codes(&data);
    let sequence = parse_sequence_header(
        pieces
            .iter()
            .find(|(code, _)| *code == 0x0f)
            .map(|(_, payload)| *payload)
            .ok_or_else(|| format!("{}: sequence header", path.display()))?,
    )
    .map_err(|error| error.to_string())?;
    let entry = parse_entry_point(
        pieces
            .iter()
            .find(|(code, _)| *code == 0x0e)
            .map(|(_, payload)| *payload)
            .ok_or_else(|| format!("{}: entry point", path.display()))?,
        &sequence,
    )
    .map_err(|error| error.to_string())?;
    let mut frames = Vec::new();
    let mut previous: Option<intra::Planes> = None;
    for (index, (_, payload)) in pieces.iter().filter(|(code, _)| *code == 0x0d).enumerate() {
        let header = advanced::parse_advanced_frame_header(payload, &sequence, &entry)
            .map_err(|error| format!("frame {index}: {error}"))?;
        let planes = match header.picture_type {
            PictureType::I | PictureType::Bi => intra::decode_intra_frame(payload, &entry, &header)
                .map_err(|e| format!("frame {index}: {e}"))?,
            PictureType::SkippedP => intra::decode_skipped_frame(previous.as_ref().unwrap()),
            PictureType::P => {
                inter::decode_p_frame(payload, &entry, &header, previous.as_ref().unwrap())
                    .map_err(|e| format!("frame {index}: {e}"))?
            }
            PictureType::B => return Err("B pictures are not implemented".into()),
        };
        frames.push([&planes.y[..], &planes.u[..], &planes.v[..]].concat());
        previous = Some(planes);
    }
    Ok(frames)
}

#[test]
#[ignore = "external FATE VC-1 corpus against the FFmpeg framemd5 oracle"]
fn conformance_framemd5() {
    let root = vectors();
    // Progressive Advanced-profile vector with one slice per picture. The
    // other FATE vectors are out of scope in the task report: SA00040 needs
    // the 8x4/4x8/4x4 transforms, SA10091 and SA20021 use resync-marker
    // slices (0x0B) inside a picture, SA10143/ilaced_twomv are interlaced,
    // and SMM0005/SMM0015 are Simple/Main profile.
    let corpus = ["SA00050.vc1"];
    let mut files = 0;
    let mut frames = 0;
    let mut equal = 0;
    let mut different = 0;
    for name in corpus {
        let path = root.join(name);
        assert!(path.exists(), "missing FATE vector {}", path.display());
        let ours = decode_progressive(&path).unwrap_or_else(|error| panic!("{error}"));
        let want = oracle_hashes(&path).unwrap_or_else(|error| panic!("{error}"));
        let hashes: Vec<String> = ours.iter().map(|frame| md5(frame)).collect();
        let matching = hashes.iter().zip(&want).filter(|(a, b)| a == b).count();
        println!(
            "{name}: {} decoded, {} oracle, {matching} equal",
            hashes.len(),
            want.len()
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
    assert!(files >= 1, "expected at least one FATE vector, saw {files}");
    assert_eq!(different, 0, "{different} divergent FATE vectors");
    assert!(
        frames >= 30,
        "expected at least 30 oracle frames, got {frames}"
    );
}
