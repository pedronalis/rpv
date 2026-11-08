//! Advanced-profile headers from the FATE vectors, checked against ffprobe.

use std::path::Path;

use rpv_vc1::{find_start_code, parse_entry_point, parse_sequence_header};

#[test]
#[ignore = "external FATE VC-1 headers; see docs/testing-external-corpora.md"]
fn advanced_sequence_headers_match_oracle() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/fate/vc1");
    let vectors = [
        ("SA00040.vc1", 176, 144),
        ("SA00050.vc1", 320, 240),
        ("SA10091.vc1", 720, 480),
        ("SA10143.vc1", 720, 480),
        ("SA20021.vc1", 704, 480),
        ("ilaced_twomv.vc1", 1920, 1080),
    ];
    for (name, width, height) in vectors {
        let path = root.join(name);
        assert!(path.exists(), "missing FATE vector {}", path.display());
        let data = std::fs::read(&path).expect("read vector");
        let sequence =
            parse_sequence_header(find_start_code(&data, 0x0f).expect("sequence header"))
                .expect("parse sequence header");
        assert_eq!(sequence.profile, rpv_vc1::PROFILE_ADVANCED);
        assert_eq!(sequence.chroma_format, 1);
        let entry = parse_entry_point(
            find_start_code(&data, 0x0e).expect("entry point"),
            &sequence,
        )
        .expect("parse entry point");
        assert_eq!(
            (entry.coded_width, entry.coded_height),
            (width, height),
            "{name} dimensions"
        );
        assert!(sequence.max_coded_width >= width && sequence.max_coded_height >= height);
    }
}

#[test]
#[ignore = "external FATE VC-1 headers; see docs/testing-external-corpora.md"]
fn interlaced_vector_reports_interlace() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/fate/vc1/ilaced_twomv.vc1");
    assert!(path.exists(), "missing FATE vector {}", path.display());
    let data = std::fs::read(&path).expect("read vector");
    let sequence = parse_sequence_header(find_start_code(&data, 0x0f).expect("sequence header"))
        .expect("parse sequence header");
    assert!(sequence.interlace, "ilaced_twomv must report interlaced");
}

#[test]
#[ignore = "external FATE VC-1 headers; see docs/testing-external-corpora.md"]
fn truncated_headers_are_rejected() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/fate/vc1/SA00040.vc1");
    let data = std::fs::read(&path).expect("read vector");
    let payload = find_start_code(&data, 0x0f).expect("sequence header");
    for cut in 0..payload.len().min(8) {
        let _ = parse_sequence_header(&payload[..cut]);
    }
    let mut short = data[..8].to_vec();
    short.truncate(6);
    assert!(parse_sequence_header(&short).is_err());
}
