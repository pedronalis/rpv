//! Frame header and bitplane conformance against the FFmpeg oracle.
//!
//! The expected sequences are the "plane encoding" lines the installed FFmpeg
//! prints at debug level while decoding each vector: mode and inversion for
//! every coded bitplane, in bitstream order. FFmpeg parses the first frame
//! once for probing and once for decoding, so the duplicated first pair at the
//! top of the log is dropped. Matching the rest proves the frame header and
//! the bitplane decoder consume exactly the right bits, including the
//! conditional-overlap and mixed-MV branches.

use std::path::Path;

use rpv_vc1::advanced::{parse_advanced_frame_header, AdvancedFrameHeader};
use rpv_vc1::{find_start_code, parse_entry_point, parse_sequence_header, split_start_codes};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Plane {
    Acpred,
    Condover,
    MvType,
    Skip,
}

fn planes(header: &AdvancedFrameHeader) -> Vec<(Plane, u8, bool)> {
    let mut out = Vec::new();
    for (kind, plane) in [
        (Plane::Acpred, &header.acpred),
        (Plane::Condover, &header.over_flags),
        (Plane::MvType, &header.mv_type),
        (Plane::Skip, &header.skip),
    ] {
        if let Some(plane) = plane {
            out.push((kind, plane.imode as u8, plane.invert));
        }
    }
    out
}

fn decoded_planes(name: &str) -> Vec<(Plane, u8, bool)> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/fate/vc1")
        .join(name);
    assert!(path.exists(), "missing FATE vector {}", path.display());
    let data = std::fs::read(&path).expect("read vector");
    let sequence = parse_sequence_header(find_start_code(&data, 0x0f).expect("sequence header"))
        .expect("parse sequence header");
    let entry = parse_entry_point(find_start_code(&data, 0x0e).expect("entry point"), &sequence)
        .expect("parse entry point");
    let mut out = Vec::new();
    for (code, payload) in split_start_codes(&data) {
        if code != 0x0d {
            continue;
        }
        let header = parse_advanced_frame_header(payload, &sequence, &entry).expect("frame header");
        out.extend(planes(&header));
    }
    out
}

const SA00040: &[(Plane, u8, bool)] = &[
        (Plane::Acpred, 6, true),
        (Plane::Condover, 3, true),
        (Plane::MvType, 6, true),
        (Plane::Skip, 1, true),
        (Plane::MvType, 3, true),
        (Plane::Skip, 3, true),
        (Plane::MvType, 3, false),
        (Plane::Skip, 6, true),
        (Plane::MvType, 2, false),
        (Plane::Skip, 5, false),
        (Plane::MvType, 4, true),
        (Plane::Skip, 1, false),
        (Plane::MvType, 5, true),
        (Plane::Skip, 2, true),
];

const SA00050: &[(Plane, u8, bool)] = &[
        (Plane::Acpred, 6, true),
        (Plane::Condover, 3, true),
        (Plane::MvType, 6, true),
        (Plane::Skip, 1, true),
        (Plane::MvType, 3, true),
        (Plane::Skip, 3, true),
        (Plane::MvType, 3, false),
        (Plane::Skip, 6, true),
        (Plane::MvType, 2, false),
        (Plane::Skip, 5, false),
        (Plane::MvType, 4, true),
        (Plane::Skip, 1, false),
        (Plane::MvType, 5, true),
        (Plane::Skip, 2, true),
        (Plane::MvType, 3, true),
        (Plane::Skip, 5, false),
        (Plane::MvType, 2, true),
        (Plane::Skip, 2, true),
        (Plane::MvType, 5, true),
        (Plane::Skip, 4, false),
        (Plane::MvType, 4, false),
        (Plane::Skip, 4, false),
        (Plane::MvType, 5, true),
        (Plane::Skip, 3, false),
        (Plane::MvType, 1, false),
        (Plane::Skip, 4, false),
        (Plane::MvType, 0, false),
        (Plane::Skip, 5, false),
        (Plane::MvType, 6, true),
        (Plane::Skip, 4, false),
];
#[test]
fn plane_modes_match_ffmpeg() {
    assert_eq!(decoded_planes("SA00040.vc1"), SA00040);
    assert_eq!(decoded_planes("SA00050.vc1"), SA00050);
}
