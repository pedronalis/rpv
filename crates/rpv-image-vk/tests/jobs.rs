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
