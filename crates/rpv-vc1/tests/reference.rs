use rpv_vc1::advanced::{AdvancedFrameHeader, MvMode};
use rpv_vc1::intra::Planes;
use rpv_vc1::{EntryPoint, PictureType};
#[test]
fn mismatched_and_truncated_references_are_rejected_before_sampling() {
    let entry = entry();
    let header = header();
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

fn entry() -> EntryPoint {
    EntryPoint {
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
    }
}
fn header() -> AdvancedFrameHeader {
    AdvancedFrameHeader {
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
        fptype: 0,
        tff: false,
        uvsamp: false,
        second_field: false,
        cur_field_type: 0,
        refdist: 0,
        bfraction: 0,
        frfd: 0,
        brfd: 0,
        numref: 0,
        reffield: false,
        dmvrange: 0,
        range_x: 0,
        range_y: 0,
        mbmode_table: 0,
        imv_table: 0,
        icbp_table: 0,
        twomv_table: 0,
        fourmv_table: 0,
        fourmvswitch: false,
        intcomp: false,
        intcompfield: 0,
        lumscale: 0,
        lumshift: 0,
        lumscale2: 0,
        lumshift2: 0,
        forward: None,
        dqprofile: 0,
        dqsbedge: 0,
        dqbilevel: false,
        altpq: 0,
    }
}

fn empty() -> Planes {
    Planes {
        width: 32,
        height: 32,
        y: vec![],
        u: vec![],
        v: vec![],
    }
}
fn valid() -> Planes {
    Planes {
        width: 32,
        height: 32,
        y: vec![0; 1024],
        u: vec![0; 256],
        v: vec![0; 256],
    }
}
#[test]
fn interlaced_frame_exports_reject_truncated_references_without_unwinding() {
    let entry = entry();
    let mut h = header();
    h.fcm = rpv_vc1::advanced::FCM_FRAME_INTERLACE;
    let p = std::panic::catch_unwind(|| {
        rpv_vc1::intfr::decode_p_frame_intfr_slices_state(
            &[0],
            &entry,
            &h,
            &empty(),
            &[],
            &mut Default::default(),
        )
    });
    assert!(
        matches!(p, Ok(Err(_))),
        "invalid P reference must return Err"
    );
    h.picture_type = PictureType::B;
    for (last, next) in [(empty(), valid()), (valid(), empty())] {
        let b = std::panic::catch_unwind(|| {
            rpv_vc1::intfr::decode_b_frame_intfr_slices_state(
                &[0],
                &entry,
                &h,
                &last,
                &next,
                &[],
                0,
                &[],
                &mut Default::default(),
            )
        });
        assert!(
            matches!(b, Ok(Err(_))),
            "invalid B reference must return Err"
        );
    }
}
#[test]
fn field_export_rejects_truncated_references_without_unwinding() {
    let mut h = header();
    h.fcm = rpv_vc1::advanced::FCM_FIELD_INTERLACE;
    let reference = rpv_vc1::field::FieldRef {
        planes: empty(),
        mbw: 2,
        mbh: 2,
        mv: vec![],
        mv_f: vec![],
        mb_intra: vec![],
    };
    for slot in 0..3 {
        let outcome = std::panic::catch_unwind(|| {
            rpv_vc1::field::decode_field_picture(
                &[0],
                0,
                &entry(),
                &h,
                &mut valid(),
                0,
                0,
                (slot == 0).then_some(&reference),
                (slot == 1).then_some(&reference),
                (slot == 2).then_some(&reference.planes),
                &mut rpv_vc1::field::FieldGrid::new(32, 32),
                &mut Default::default(),
            )
        });
        assert!(
            matches!(outcome, Ok(Err(_))),
            "invalid field reference {slot} must return Err"
        );
    }
}

#[test]
fn field_export_validates_motion_metadata_geometry_and_field_selection() {
    use rpv_vc1::field::{FieldGrid, FieldRef};
    let mut h = header();
    h.fcm = rpv_vc1::advanced::FCM_FIELD_INTERLACE;
    for fault in 0..9 {
        let mut reference = FieldRef {
            planes: valid(),
            mbw: 2,
            mbh: 2,
            mv: vec![[0; 2]; 25],
            mv_f: vec![0; 25],
            mb_intra: vec![0; 4],
        };
        let mut grid = FieldGrid::new(32, 32);
        let mut output = valid();
        match fault {
            0 => reference.mv.clear(),
            1 => reference.mv_f.clear(),
            2 => reference.mb_intra.clear(),
            3 => grid.cbp.clear(),
            4 => grid.mv[0].clear(),
            5 => output.y.clear(),
            8 => reference.mbw = 1,
            _ => {}
        }
        let parity = if fault == 6 { 2 } else { 0 };
        let field = if fault == 7 { 2 } else { 0 };
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            rpv_vc1::field::decode_field_picture(
                &[0],
                0,
                &entry(),
                &h,
                &mut output,
                parity,
                field,
                None,
                Some(&reference),
                None,
                &mut grid,
                &mut Default::default(),
            )
        }));
        assert!(
            matches!(outcome,Ok(Err(rpv_core::Error::Invalid(reason))) if reason.contains("incompatible")),
            "field metadata fault {fault} must return Invalid before parsing/sampling"
        );
    }
}

#[test]
fn frame_reference_grid_does_not_require_unused_bottom_sentinel_row() {
    let mut h = header();
    h.fcm = rpv_vc1::advanced::FCM_FIELD_INTERLACE;
    // Frame-interlaced references have 4 block rows at stride5, with no
    // extra row. Both frame and field references are valid for a field.
    let reference = rpv_vc1::field::FieldRef {
        planes: valid(),
        mbw: 2,
        mbh: 2,
        mv: vec![[0; 2]; 20],
        mv_f: vec![0; 20],
        mb_intra: vec![0; 4],
    };
    let result = rpv_vc1::field::decode_field_picture(
        &[],
        0,
        &entry(),
        &h,
        &mut valid(),
        0,
        0,
        None,
        Some(&reference),
        None,
        &mut rpv_vc1::field::FieldGrid::new(32, 32),
        &mut Default::default(),
    );
    assert!(
        matches!(result,Err(rpv_core::Error::Invalid(ref reason)) if reason.contains("bitstream ended")),
        "valid frame metadata must reach the empty bitstream: {result:?}"
    );
}
