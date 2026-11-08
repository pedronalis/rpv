//! FATE framemd5 conformance for the VC-1/WMV3 vectors.
//!
//! Every vector listed as supported must match the installed FFmpeg oracle
//! frame for frame. A missing vector or a read error fails with its path
//! instead of being counted as a divergence. Vectors that still need a
//! feature this decoder does not implement are reported by name.

#[path = "../../../tests/support/video_oracle.rs"]
mod oracle;

use std::path::{Path, PathBuf};
use std::process::Command;

use rpv_vc1::{
    Esc3, PictureType, advanced, inter, intra, parse_entry_point, parse_sequence_header,
    parse_slices, split_start_codes,
};

fn vectors() -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/fate/vc1");
    oracle::verify_corpus(&root, include_str!("data/fate-manifest.sha256"))
        .expect("pinned VC-1 corpus");
    root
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
    let supported = ["SA00040.vc1", "SA00050.vc1", "SA10091.vc1", "SA20021.vc1"];
    let unsupported = [
        ("SA10143.vc1", "interlaced frame pictures and B pictures"),
        (
            "ilaced_twomv.vc1",
            "interlaced frame pictures and B pictures",
        ),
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
        if matching != want.len() {
            for (i, (a, b)) in hashes.iter().zip(&want).enumerate() {
                if a != b {
                    println!("{name}: first differing frame {i}");
                    break;
                }
            }
        }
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
    assert!(files >= 4, "expected at least four proved FATE vectors");
    assert_eq!(different, 0, "{different} divergent FATE vectors");
    assert!(
        frames >= 135,
        "expected at least 135 oracle frames, got {frames}"
    );
}

/// Parse the `vc1test` container (SMPTE 421M Annex L) used by the FATE
/// Simple/Main vectors: a header with the sequence header extradata and the
/// coded size, then one length-prefixed packet per picture.
struct Rcv {
    extradata: Vec<u8>,
    width: usize,
    height: usize,
    packets: Vec<Vec<u8>>,
}

fn read_rcv(data: &[u8]) -> Result<Rcv, String> {
    if data.len() < 24 || data[3] != 0xc5 {
        return Err("not a vc1test stream".into());
    }
    let size = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
    if size < 4 {
        return Err("bad vc1test extradata size".into());
    }
    let extradata = data[8..12].to_vec();
    let mut offset = 8 + size;
    let height = u32::from_le_bytes([
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
    ]) as usize;
    let width = u32::from_le_bytes([
        data[offset + 4],
        data[offset + 5],
        data[offset + 6],
        data[offset + 7],
    ]) as usize;
    offset += 12 + 8 + 4;
    let mut packets = Vec::new();
    while offset + 8 <= data.len() {
        let frame_size = data[offset] as usize
            | (data[offset + 1] as usize) << 8
            | (data[offset + 2] as usize) << 16;
        offset += 8;
        if offset + frame_size > data.len() {
            return Err("truncated vc1test packet".into());
        }
        packets.push(data[offset..offset + frame_size].to_vec());
        offset += frame_size;
    }
    Ok(Rcv {
        extradata,
        width,
        height,
        packets,
    })
}

/// Decode a Simple/Main elementary stream in decode order.
fn decode_simple(path: &Path) -> Result<Vec<Vec<u8>>, String> {
    let data = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let Rcv {
        extradata,
        width,
        height,
        packets,
    } = read_rcv(&data)?;
    let sequence = rpv_vc1::simple::parse_sequence_header(&extradata)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    let mbw = width.div_ceil(16);
    let mbh = height.div_ceil(16);
    let mut decoded: Vec<(rpv_vc1::PictureType, Vec<u8>)> = Vec::new();
    let mut last: Option<rpv_vc1::simple::PPicture> = None;
    let mut upcoming: Option<rpv_vc1::simple::PPicture> = None;
    let mut rnd = false;
    for (index, packet) in packets.iter().enumerate() {
        let mut header = rpv_vc1::simple::parse_frame_header(packet, &sequence, mbw, mbh)
            .map_err(|error| format!("{}: frame {index}: {error}", path.display()))?;
        header.update_rnd(rnd);
        rnd = header.rnd;
        let picture_type = header.picture_type;
        let picture = match picture_type {
            rpv_vc1::PictureType::I => {
                let planes =
                    rpv_vc1::simple::decode_i_frame(packet, &sequence, &header, width, height)
                        .map_err(|error| format!("{}: frame {index}: {error}", path.display()))?;
                rpv_vc1::simple::PPicture {
                    planes,
                    motion: vec![[0, 0]; mbw * mbh],
                }
            }
            rpv_vc1::PictureType::P => {
                let reference = upcoming.as_ref().ok_or_else(|| {
                    format!("{}: frame {index}: P without reference", path.display())
                })?;
                rpv_vc1::simple::decode_p_frame(
                    packet,
                    &sequence,
                    &header,
                    &reference.planes,
                    width,
                    height,
                )
                .map_err(|error| format!("{}: frame {index}: {error}", path.display()))?
            }
            rpv_vc1::PictureType::B => {
                let previous = last.as_ref().ok_or_else(|| {
                    format!(
                        "{}: frame {index}: B without previous reference",
                        path.display()
                    )
                })?;
                let following = upcoming.as_ref().ok_or_else(|| {
                    format!(
                        "{}: frame {index}: B without next reference",
                        path.display()
                    )
                })?;
                let planes = rpv_vc1::simple::decode_b_frame(
                    packet, &sequence, &header, previous, following, width, height,
                )
                .map_err(|error| format!("{}: frame {index}: {error}", path.display()))?;
                decoded.push((
                    picture_type,
                    [&planes.y[..], &planes.u[..], &planes.v[..]].concat(),
                ));
                continue;
            }
            other => {
                return Err(format!(
                    "{}: frame {index}: unsupported {other:?} picture",
                    path.display()
                ));
            }
        };
        decoded.push((
            picture_type,
            [
                &picture.planes.y[..],
                &picture.planes.u[..],
                &picture.planes.v[..],
            ]
            .concat(),
        ));
        last = upcoming.take();
        upcoming = Some(picture);
    }
    // Display order: the first anchor, then for every following anchor the B
    // pictures that follow it in decode order, then the anchor itself.
    let mut frames = Vec::new();
    let mut index = 0;
    if let Some((_, bytes)) = decoded.first() {
        frames.push(bytes.clone());
        index = 1;
    }
    while index < decoded.len() {
        let anchor = index;
        index += 1;
        while index < decoded.len() && decoded[index].0 == rpv_vc1::PictureType::B {
            frames.push(decoded[index].1.clone());
            index += 1;
        }
        frames.push(decoded[anchor].1.clone());
    }
    Ok(frames)
}

#[test]
#[ignore = "external FATE WMV3 corpus against the FFmpeg framemd5 oracle"]
fn conformance_simple_framemd5() {
    let root = vectors();
    // Main-profile I, P and B pictures are proved against the oracle.
    let supported = ["SMM0005.rcv", "SMM0015.rcv"];
    let unsupported: [(&str, &str); 0] = [];
    let mut files = 0;
    let mut frames = 0;
    let mut different = 0;
    for name in supported {
        let path = root.join(name);
        assert!(path.exists(), "missing FATE vector {}", path.display());
        let ours = decode_simple(&path).unwrap_or_else(|error| panic!("{error}"));
        let want = oracle_hashes(&path).unwrap_or_else(|error| panic!("{error}"));
        let hashes: Vec<String> = ours.iter().map(|frame| md5(frame)).collect();
        let matching = hashes.iter().zip(&want).filter(|(a, b)| a == b).count();
        if matching != want.len() {
            for (i, (a, b)) in hashes.iter().zip(&want).enumerate() {
                if a != b {
                    println!("{name}: first differing frame {i}");
                    break;
                }
            }
        }
        println!(
            "{name}: {} decoded, {} oracle, {matching} equal",
            hashes.len(),
            want.len()
        );
        if hashes.len() != want.len() || matching != want.len() {
            different += 1;
        }
        files += 1;
        frames += want.len();
    }
    for (name, reason) in unsupported {
        let path = root.join(name);
        assert!(path.exists(), "missing FATE vector {}", path.display());
        println!("{name}: not proved ({reason})");
    }
    println!("{files} files equal, {different} different, {frames} frames");
    assert_eq!(different, 0, "{different} divergent Simple/Main vectors");
    assert!(
        files >= 2,
        "expected at least two proved Simple/Main vectors"
    );
    assert!(
        frames >= 49,
        "expected at least 49 oracle frames, got {frames}"
    );
}
