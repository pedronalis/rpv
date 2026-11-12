//! Parameter set dependencies: a PPS is interpreted against the SPS it
//! names, so a re-sent SPS with the same id re-derives the stored PPS.
use rpv_core::{Codec, Packet, Rational, StreamInfo, StreamKind};
use rpv_h264::{Event, Parser, nal_units, syntax};

fn info() -> StreamInfo {
    StreamInfo {
        index: 0,
        kind: StreamKind::Video,
        codec: Codec::H264,
        time_base: Rational { num: 1, den: 25 },
        language: None,
        title: None,
        default: true,
        forced: false,
        extradata: Vec::new(),
        width: 0,
        height: 0,
        sample_rate: 0,
        channels: 0,
    }
}

fn packet(nals: &[&[u8]]) -> Packet {
    let mut data = Vec::new();
    for nal in nals {
        data.extend_from_slice(&[0, 0, 0, 1]);
        data.extend_from_slice(nal);
    }
    Packet {
        stream: 0,
        pts: Some(0),
        dts: Some(0),
        duration: None,
        keyframe: true,
        data,
    }
}

#[test]
fn resent_sps_rederives_the_stored_pps() {
    // Both 4:2:0 with SPS id 0: one SPS carries scaling matrices, the
    // other none; the PPS signals pic_scaling_matrix_present_flag, so its
    // absent lists fall back to the SPS matrices (rule B) or to the
    // default lists (rule A) depending on the SPS (clause 7.4.2.2).
    let matrix = include_bytes!("../../rpv-h264sw/tests/data/high8-inter-cavlc.h264");
    let plain = include_bytes!("../../rpv-h264sw/tests/data/yuv420p-cavlc-cqm.h264");
    let matrix = nal_units(matrix, 0).unwrap();
    let plain = nal_units(plain, 0).unwrap();
    let find = |nals: &[&[u8]], kind: u8| -> Vec<u8> {
        nals.iter().find(|n| n[0] & 31 == kind).unwrap().to_vec()
    };
    let (sps_matrix, sps_plain) = (find(&matrix, 7), find(&plain, 7));
    let (pps, idr) = (find(&plain, 8), find(&plain, 5));
    let s_matrix = syntax::parse_sps(&sps_matrix).unwrap();
    let s_plain = syntax::parse_sps(&sps_plain).unwrap();
    assert_eq!((s_matrix.id, s_plain.id), (0, 0));
    assert!(s_matrix.scaling_present && !s_plain.scaling_present);
    let expected = syntax::parse_pps(&pps, &s_plain).unwrap();
    let stale = syntax::parse_pps(&pps, &s_matrix).unwrap();
    assert!(
        stale.scaling.ScalingList4x4 != expected.scaling.ScalingList4x4
            || stale.scaling.ScalingList8x8 != expected.scaling.ScalingList8x8,
        "the fixture PPS must depend on the SPS matrices"
    );
    let mut parser = Parser::new(&info()).unwrap();
    // The PPS arrives while the SPS with matrices is stored; the plain SPS
    // then replaces id 0 without a new PPS.
    parser.push(&packet(&[&sps_matrix, &pps])).unwrap();
    let mut events = parser.push(&packet(&[&sps_plain, &idr])).unwrap();
    events.extend(parser.flush());
    let params = events
        .iter()
        .rev()
        .find_map(|e| match e {
            Event::Params(p) => Some(p.clone()),
            _ => None,
        })
        .expect("parameters of the decoded picture");
    assert!(!params.sps.scaling_present);
    assert_eq!(
        params.pps.scaling.ScalingList8x8,
        expected.scaling.ScalingList8x8
    );
    assert_eq!(
        params.pps.scaling.ScalingList4x4,
        expected.scaling.ScalingList4x4
    );
    assert_eq!(params.pps.second_chroma_qp, expected.second_chroma_qp);
    assert_eq!(params.pps.transform8, expected.transform8);
}
