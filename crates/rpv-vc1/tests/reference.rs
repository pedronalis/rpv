use rpv_vc1::advanced::{AdvancedFrameHeader, MvMode};
use rpv_vc1::intra::Planes;
use rpv_vc1::{EntryPoint, PictureType};
#[test]
fn mismatched_and_truncated_references_are_rejected_before_sampling() {
    let entry = EntryPoint {
        broken_link: false,
        closed_entry: false,
        panscan: false,
        refdist_flag: false,
        coded_width: 32,
        coded_height: 32,
        loop_filter: false,
        fastuvmc: false,
        extended_mv: false,
        extended_dmv: false,
        dquant: 0,
        vstransform: false,
        overlap: false,
        quantizer_mode: 0,
        range_mapy: None,
        range_mapuv: None,
    };
    let header = AdvancedFrameHeader {
        fcm: 0,
        field_mode: false,
        picture_type: PictureType::P,
        rptfrm: None,
        rnd: false,
        interpfrm: false,
        pqindex: 8,
        pq: 8,
        halfpq: false,
        pquantizer: true,
        mv_mode: Some(MvMode::OneMv),
        mv_mode2: None,
        mvrange: 0,
        k_x: 0,
        k_y: 0,
        ttmbf: false,
        ttfrm: 0,
        mv_table_index: 0,
        cbptab: 0,
        c_ac_table_index: 0,
        y_ac_table_index: 0,
        dc_table_index: 0,
        bits: 0,
        acpred: None,
        condover: 0,
        over_flags: None,
        fieldtx: None,
        mv_type: None,
        skip: None,
        direct: None,
        dquantfrm: false,
    };
    for reference in [
        Planes {
            width: 16,
            height: 16,
            y: vec![0; 256],
            u: vec![0; 64],
            v: vec![0; 64],
        },
        Planes {
            width: 32,
            height: 32,
            y: vec![],
            u: vec![],
            v: vec![],
        },
    ] {
        assert!(rpv_vc1::inter::decode_p_frame(&[0], &entry, &header, &reference).is_err());
    }
}
