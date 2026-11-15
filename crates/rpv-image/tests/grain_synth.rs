use rpv_image::restore::grain::{self, Frame, Plane};

fn model() -> grain::Model {
    let mut g = grain::empty();
    g.num_y_points = 2;
    g.point_y_value[..2].copy_from_slice(&[0, 255]);
    g.point_y_scaling[..2].copy_from_slice(&[24, 24]);
    g.ar_coeffs_y_plus_128[3] = (128_u8 + 32) as i8;
    g.flags.set_overlap_flag(1);
    g
}
fn frame(p: &[Vec<f64>; 3], depth: u8) -> Frame<'_> {
    Frame {
        planes: std::array::from_fn(|i| Plane {
            data: &p[i],
            width: if i == 0 { 512 } else { 256 },
            height: if i == 0 { 256 } else { 128 },
        }),
        depth,
        quantizer_step: None,
    }
}
fn plain(depth: u8) -> [Vec<f64>; 3] {
    std::array::from_fn(|p| {
        vec![128.0 * f64::from(1_u32 << (depth - 8)); if p == 0 { 512 * 256 } else { 256 * 128 }]
    })
}
#[test]
fn empty_model_is_exact_identity() {
    let mut p = plain(10);
    p[0][0] = 427.125;
    assert_eq!(
        grain::synthesize(&frame(&p, 10), &grain::empty(), 17).unwrap(),
        p
    );
}
#[test]
fn measured_av1_grain_is_seeded_and_recovers_amplitude_and_shape() {
    for depth in [8, 10] {
        let p = plain(depth);
        let g = model();
        let a = grain::synthesize(&frame(&p, depth), &g, 71).unwrap();
        assert_eq!(a, grain::synthesize(&frame(&p, depth), &g, 71).unwrap());
        assert_ne!(a, grain::synthesize(&frame(&p, depth), &g, 72).unwrap());
        let measured = grain::measure(&[frame(&a, depth)]).unwrap();
        let sigma = f64::from(measured.point_y_scaling[measured.num_y_points as usize / 2]) / 8.0;
        assert!(
            (sigma / 3.0 - 1.0).abs() <= 0.10,
            "depth={depth} sigma={sigma}"
        );
        let rho = (measured.ar_coeffs_y_plus_128[3] as u8 as f64 - 128.0) / 128.0;
        assert!((rho - 0.25).abs() <= 0.1, "rho={rho}");
    }
}
#[test]
fn missing_amplitude_is_nonnegative_and_proportional_to_loss() {
    let g = model();
    assert_eq!(grain::missing(&g, 0.0, 1.0).point_y_scaling[0], 0);
    assert_eq!(grain::missing(&g, 0.5, 1.0).point_y_scaling[0], 12);
    assert_eq!(grain::missing(&g, 1.0, 0.5).point_y_scaling[0], 12);
    assert_eq!(grain::missing(&g, -1.0, 1.0).point_y_scaling[0], 0);
}

#[test]
fn ramp_takes_one_second_of_new_pictures_and_freezes_on_retention() {
    let mut ramp = grain::Ramp::default();
    let g = model();
    assert_eq!(ramp.update(None, 1, 0.25), 0.0);
    assert_eq!(ramp.update(Some(&g), 1, 0.25), 0.0);
    assert_eq!(ramp.update(Some(&g), 2, 0.25), 0.25);
    assert_eq!(ramp.update(Some(&g), 2, 9.0), 0.25);
    assert_eq!(ramp.update(Some(&g), 3, 0.25), 0.5);
    assert_eq!(ramp.update(Some(&g), 4, 0.5), 1.0);
    assert_eq!(ramp.update(Some(&g), 5, 0.5), 1.0);
    assert_eq!(ramp.update(None, 6, 0.25), 0.0);
}

#[test]
fn av1_curves_and_chroma_keep_measured_amplitude() {
    for depth in [8, 10] {
        let p = plain(depth);
        for scaling in [1u8, 2, 4, 6, 8, 12, 16, 24, 40] {
            let mut g = model();
            g.point_y_scaling[..2].fill(scaling);
            g.ar_coeffs_y_plus_128[3] = 128u8 as i8;
            g.num_cb_points = 2;
            g.point_cb_value[..2].copy_from_slice(&[0, 255]);
            g.point_cb_scaling[..2].fill(scaling);
            g.num_cr_points = 2;
            g.point_cr_value[..2].copy_from_slice(&[0, 255]);
            g.point_cr_scaling[..2].fill(scaling);
            let a = grain::synthesize(&frame(&p, depth), &g, 91).unwrap();
            // Measure energy directly, including amplitudes below the estimator's
            // intentional .75-code detection floor and 1/8-code model quantization.
            for plane in &a {
                let mean = plane.iter().sum::<f64>() / plane.len() as f64;
                let sigma = (plane.iter().map(|v| (v - mean).powi(2)).sum::<f64>()
                    / plane.len() as f64)
                    .sqrt()
                    / f64::from(1u32 << (depth - 8));
                assert!(
                    (sigma / (f64::from(scaling) / 8.0) - 1.0).abs() <= 0.1,
                    "depth={depth}, scale={scaling}, sigma={sigma}"
                );
            }
        }
    }
}
