//! Advanced-profile picture types against the FFmpeg oracle.

use std::path::Path;

use rpv_vc1::{PictureType, parse_frame_header, parse_sequence_header, split_start_codes};

#[test]
#[ignore = "external FATE VC-1 headers; see docs/testing-external-corpora.md"]
fn advanced_picture_types_match_oracle() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/fate/vc1");
    // ffprobe -show_frames picture types for the first frames, in decode order.
    // Progressive Advanced-profile vectors. Field-interlaced frames carry one
    // header per field and need the field-pair state that is not implemented.
    let cases: [(&str, &[&str]); 3] = [
        ("SA00040.vc1", &["I", "P", "P", "P", "P", "P", "P", "P"]),
        ("SA00050.vc1", &["I", "P", "P", "P", "P", "P", "P", "P"]),
        ("SA10091.vc1", &["I", "P", "P", "P", "P", "P", "P", "P"]),
    ];
    for (name, expected) in cases {
        let path = root.join(name);
        assert!(path.exists(), "missing FATE vector {}", path.display());
        let data = std::fs::read(&path).expect("read vector");
        let pieces = split_start_codes(&data);
        let sequence = parse_sequence_header(
            pieces
                .iter()
                .find(|(code, _)| *code == 0x0f)
                .map(|(_, payload)| *payload)
                .expect("sequence header"),
        )
        .expect("parse sequence header");
        let frames: Vec<_> = pieces
            .iter()
            .filter(|(code, _)| *code == 0x0d)
            .map(|(_, payload)| parse_frame_header(payload, &sequence).expect("frame header"))
            .collect();
        assert!(
            frames.len() >= expected.len(),
            "{name}: {} frames",
            frames.len()
        );
        let got: Vec<&str> = frames
            .iter()
            .map(|frame| match frame.picture_type {
                PictureType::I => "I",
                PictureType::P | PictureType::SkippedP => "P",
                PictureType::B => "B",
                PictureType::Bi => "BI",
            })
            .collect();
        assert_eq!(&got[..expected.len()], expected, "{name} picture types");
    }
}
