use rpv_image_vk::{Job, Plane};
#[test]
fn plane_rejects_overflow_truncation_and_aliasing_before_gpu() {
    let p = Plane {
        width: 3,
        height: 2,
        offset: 1,
        row_stride: 8,
        pixel_stride: 2,
        component_bytes: 2,
        bit_shift: 6,
    };
    assert!(Job::unpack(&[0; 15], p).is_ok());
    assert!(Job::unpack(&[0; 14], p).is_err());
    assert!(
        Job::unpack(
            &[0; 30],
            Plane {
                offset: usize::MAX,
                ..p
            }
        )
        .is_err()
    );
    assert!(
        Job::unpack(
            &[0; 30],
            Plane {
                pixel_stride: 1,
                ..p
            }
        )
        .is_err()
    );
    assert!(Job::unpack(&[0; 30], Plane { row_stride: 5, ..p }).is_err());
}
#[test]
fn filter_rejects_bad_tables_nonfinite_and_dimension_mismatch() {
    use rpv_image::{
        Filter,
        filter::{Axis, weights},
    };
    let w = weights(Filter::CatmullRom, 3, 7, 0.0).unwrap();
    assert!(Job::filter(&w, &[1.0, 2.0, 3.0], 3, 1, Axis::Horizontal, 1.0).is_ok());
    assert!(Job::filter(&w, &[1.0, 2.0, f32::NAN], 3, 1, Axis::Horizontal, 1.0).is_err());
    assert!(Job::filter(&w, &[1.0, 2.0, 3.0], 3, 1, Axis::Vertical, 1.0).is_err());
    let mut malformed = w.clone();
    malformed.rows[0].taps[0].index = 3;
    assert!(Job::filter(&malformed, &[1.0, 2.0, 3.0], 3, 1, Axis::Horizontal, 1.0).is_err());
    let mut malformed = w.clone();
    malformed.rows[0].central[0] = 3;
    assert!(Job::filter(&malformed, &[1.0, 2.0, 3.0], 3, 1, Axis::Horizontal, 1.0).is_err());
}
#[test]
fn tone_noise_parameters_fail_before_gpu_on_invalid_data() {
    use rpv_image::noise::Deband;
    assert!(Job::histogram(&[100.0], 1).is_err());
    assert!(Job::histogram(&[f32::NAN], 256).is_err());
    assert!(Job::histogram(&[10001.0], 256).is_err());
    assert!(Job::quantize(&[[0.5; 3]], 1, 1, 0, 7, true).is_err());
    assert!(Job::quantize(&[[f32::INFINITY; 3]], 1, 1, 0, 8, true).is_err());
    assert!(
        Job::deband(
            &[[0.5; 3]],
            1,
            1,
            Deband {
                radius: 0,
                ..Default::default()
            }
        )
        .is_err()
    );
    assert!(Job::deband(&[[1.01; 3]], 1, 1, Deband::default()).is_err());
    assert!(Job::blend(&[[0.0; 3]], &[[203.0, 203.0, 203.0, 1.1]]).is_err());
    assert!(Job::random_hash(&[]).is_err());
    assert!(Job::half_precision(&[f32::NAN]).is_err());
}
#[test]
fn fp32_color_domain_rejects_collapsed_luminance_parameters() {
    use rpv_image::{
        ColorSpec, Range, Target,
        color::{Reference, Transform},
    };
    let spec = ColorSpec {
        matrix: 1,
        primaries: 1,
        transfer: 1,
        range: Range::Limited,
        chroma_location: None,
        bit_depth: 10,
    };
    let transform = Transform::new(
        spec,
        Target {
            black_nits: 202.9999999,
            ..Target::sdr(203.0)
        },
    )
    .unwrap();
    assert!(Job::color(&[[203.0; 3]], &transform, true).is_err());
    let transform = Transform::new(spec, Target::sdr(1e-100)).unwrap();
    assert!(Job::color(&[[0.0; 3]], &transform, true).is_err());
    let transform = Transform::with_reference(
        spec,
        Target::sdr(203.0),
        Reference {
            sdr_white_nits: 1e-100,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(Job::color(&[[0.0; 3]], &transform, false).is_err());
}
#[test]
fn extended_h273_matrices_primaries_and_gbr_matrix_normalization_build_cleanly() {
    use rpv_image::{ColorSpec, Range, Target, color::Transform};
    use rpv_image_vk::graph::{Packing, Plan, Settings, Source};
    for matrix in [4, 8, 10] {
        let spec = ColorSpec {
            matrix,
            primaries: 9,
            transfer: 14,
            range: Range::Limited,
            chroma_location: None,
            bit_depth: 10,
        };
        assert!(Job::ycbcr(&[[512.0, 512.0, 512.0]], spec).is_ok());
    }
    for primaries in [4, 7, 8, 11, 22] {
        let spec = ColorSpec {
            matrix: 1,
            primaries,
            transfer: 1,
            range: Range::Limited,
            chroma_location: None,
            bit_depth: 8,
        };
        let tr = Transform::new(spec, Target::sdr(203.0)).unwrap();
        assert!(Job::color(&[[0.5; 3]], &tr, false).is_ok());
    }
    let mut gbr_color = rpv_image::metadata::sdr_preset(10);
    gbr_color.matrix = 2;
    let plan = Plan::new(
        Settings {
            source: Source {
                extent: [64, 64],
                crop: [0, 0],
                visible: [64, 64],
                subsampling: [0, 0],
                packing: Packing::Gbr,
                depth: 10,
            },
            output: [64, 64],
            canvas: [64, 64],
            origin: [0, 0],
            color: gbr_color,
            target: Target::sdr(203.0),
            source_peak_nits: 203.0,
            filter: rpv_image::Filter::CatmullRom,
            tone: rpv_image::ToneMap::Bt2390,
            tone_domain: rpv_image::ToneDomain::Channel,
            antiring: 1.0,
            dither: false,
            deband: Default::default(),
            deblock: false,
            clean: false,
            dering: false,
            denoise: false,
            guard: false,
            edge: false,
            neural: false,
            chroma_guided: false,
            measure_peak: false,
            linear_fp16: false,
        },
        0,
    )
    .unwrap();
    assert_eq!(plan.settings().color.matrix, 0);
}
