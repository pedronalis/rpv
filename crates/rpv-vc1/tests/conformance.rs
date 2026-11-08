//! FATE framemd5 conformance for the VC-1/WMV3 vectors.
//!
//! Every vector listed as supported must match the installed FFmpeg oracle
//! frame for frame. A missing vector or a read error fails with its path
//! instead of being counted as a divergence. Vectors that still need a
//! feature this decoder does not implement are reported by name.

use std::path::{Path, PathBuf};
use std::process::Command;

use rpv_vc1::{
    Esc3, PictureType, advanced, inter, intra, parse_entry_point, parse_sequence_header,
    parse_slices, split_start_codes,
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

/// Decode an Advanced-profile elementary stream, including resync-marker
/// slices, and return one concatenated Y/U/V frame per picture.
fn decode_advanced(path: &Path) -> Result<Vec<Vec<u8>>, String> {
    let data = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let pieces = split_start_codes(&data);
    let sequence = parse_sequence_header(
        pieces
            .iter()
            .find(|(code, _)| *code == 0x0f)
            .map(|(_, payload)| *payload)
            .ok_or_else(|| format!("{}: sequence header", path.display()))?,
    )
    .map_err(|error| format!("{}: {error}", path.display()))?;
    let entry = parse_entry_point(
        pieces
            .iter()
            .find(|(code, _)| *code == 0x0e)
            .map(|(_, payload)| *payload)
            .ok_or_else(|| format!("{}: entry point", path.display()))?,
        &sequence,
    )
    .map_err(|error| format!("{}: {error}", path.display()))?;

    let mut frames = Vec::new();
    let mut previous: Option<intra::Planes> = None;
    let mut esc3 = Esc3::default();
    let mut index = 0;
    let mut picture = 0;
    while index < pieces.len() {
        let (code, payload) = pieces[index];
        if code != 0x0d {
            index += 1;
            continue;
        }
        let mut next = index + 1;
        let mut extras = Vec::new();
        while next < pieces.len() && pieces[next].0 == 0x0b {
            extras.push(pieces[next].1);
            next += 1;
        }
        let header = advanced::parse_advanced_frame_header(payload, &sequence, &entry)
            .map_err(|error| format!("{}: frame {picture}: {error}", path.display()))?;
        let slices = parse_slices(&extras, &sequence, &entry, &header)
            .map_err(|error| format!("{}: frame {picture}: {error}", path.display()))?;
        let planes = match header.picture_type {
            PictureType::I | PictureType::Bi => {
                intra::decode_intra_frame_slices_state(payload, &entry, &header, &slices, &mut esc3)
            }
            PictureType::SkippedP => Ok(intra::decode_skipped_frame(
                previous.as_ref().ok_or_else(|| {
                    format!(
                        "{}: frame {picture}: skipped without reference",
                        path.display()
                    )
                })?,
            )),
            PictureType::P => {
                let reference = previous.as_ref().ok_or_else(|| {
                    format!("{}: frame {picture}: P without reference", path.display())
                })?;
                inter::decode_p_frame_slices_state(
                    payload, &entry, &header, reference, &slices, &mut esc3,
                )
            }
            PictureType::B => Err(rpv_core::Error::Unsupported("B pictures".into())),
        }
        .map_err(|error| format!("{}: frame {picture}: {error}", path.display()))?;
        frames.push([&planes.y[..], &planes.u[..], &planes.v[..]].concat());
        previous = Some(planes);
        picture += 1;
        index = next;
    }
    Ok(frames)
}

#[test]
#[ignore = "external FATE VC-1 corpus against the FFmpeg framemd5 oracle"]
fn conformance_framemd5() {
    let root = vectors();
    // The vectors this task proves exact. The remaining FATE files are
    // reported below with the feature that is still missing.
    let supported = ["SA00040.vc1", "SA00050.vc1"];
    let unsupported = [
        (
            "SA10091.vc1",
            "P pictures with resync-marker slices (intra pictures are exact)",
        ),
        (
            "SA20021.vc1",
            "P pictures with resync-marker slices (intra pictures are exact)",
        ),
        ("SA10143.vc1", "interlaced frame pictures and B pictures"),
        (
            "ilaced_twomv.vc1",
            "interlaced frame pictures and B pictures",
        ),
        ("SMM0005.rcv", "Simple/Main profile and WMV3"),
        ("SMM0015.rcv", "Simple/Main profile and WMV3"),
    ];

    let mut files = 0;
    let mut frames = 0;
    let mut equal = 0;
    let mut different = 0;
    for name in supported {
        let path = root.join(name);
        assert!(path.exists(), "missing FATE vector {}", path.display());
        let ours = decode_advanced(&path).unwrap_or_else(|error| panic!("{error}"));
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
    for (name, reason) in unsupported {
        let path = root.join(name);
        assert!(path.exists(), "missing FATE vector {}", path.display());
        println!("{name}: not proved ({reason})");
    }
    println!("{equal} files equal, {different} different, {frames} frames");
    assert!(files >= 2, "expected at least two proved FATE vectors");
    assert_eq!(different, 0, "{different} divergent FATE vectors");
    assert!(
        frames >= 45,
        "expected at least 45 oracle frames, got {frames}"
    );
}
