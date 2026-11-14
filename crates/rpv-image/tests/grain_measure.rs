use rpv_image::restore::grain::{self, Frame, Plane};

fn picture(depth: u8, sigma: f64, correlation: f64) -> [Vec<f64>; 3] {
    let mut rng = 41_u32;
    std::array::from_fn(|p| {
        let (w, h) = if p == 0 { (512, 256) } else { (256, 128) };
        let mut out = vec![0.0; w * h];
        for y in 0..h {
            let mut previous = 0.0;
            for x in 0..w {
                let mut uniform = || {
                    rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
                    (f64::from(rng) + 1.0) / 4294967297.0
                };
                let n = (-2.0 * uniform().ln()).sqrt() * (std::f64::consts::TAU * uniform()).cos();
                previous = correlation * previous + sigma * n;
                let base = if p == 0 {
                    40.0 + x as f64 * 160.0 / w as f64
                } else {
                    128.0
                };
                out[y * w + x] = (base + previous) * f64::from(1_u32 << (depth - 8));
            }
        }
        out
    })
}
fn frame(planes: &[Vec<f64>; 3], depth: u8, step: Option<f64>) -> Frame<'_> {
    Frame {
        planes: std::array::from_fn(|p| Plane {
            data: &planes[p],
            width: if p == 0 { 512 } else { 256 },
            height: if p == 0 { 256 } else { 128 },
        }),
        depth,
        quantizer_step: step,
    }
}

#[test]
fn known_grain_amplitude_and_neighbor_correlation() {
    for depth in [8, 10] {
        for correlation in [0.0, 0.35, 0.65] {
            let planes = picture(depth, 2.5, correlation);
            let model = grain::measure(&[frame(&planes, depth, Some(2.0))]).unwrap();
            assert!(model.num_y_points > 0);
            let measured = f64::from(model.point_y_scaling[model.num_y_points as usize / 2]) / 8.0;
            assert!(
                (measured / 2.5 - 1.0).abs() <= 0.15,
                "depth={depth} rho={correlation} sigma={measured}"
            );
            let rho = (model.ar_coeffs_y_plus_128[3] as u8 as f64 - 128.0) / 128.0;
            assert!(
                (rho - correlation).abs() <= 0.1,
                "rho={rho} expected={correlation}"
            );
            assert!(model.num_cb_points > 0 && model.num_cr_points > 0);
        }
    }
}
#[test]
fn no_grain_is_empty_and_measurement_is_deterministic() {
    let plain = picture(8, 0.0, 0.0);
    assert_eq!(
        grain::measure(&[frame(&plain, 8, None)])
            .unwrap()
            .num_y_points,
        0
    );
    assert_eq!(grain::measure(&[]).unwrap().num_y_points, 0);
    let planes = picture(10, 3.0, 0.35);
    let first = grain::measure(&[frame(&planes, 10, Some(1.0))]).unwrap();
    let second = grain::measure(&[frame(&planes, 10, Some(1.0))]).unwrap();
    assert_eq!(grain::encode(&first), grain::encode(&second));
}
#[test]
fn less_compressed_frames_win_and_invalid_input_is_rejected() {
    let grainy = picture(8, 2.5, 0.35);
    let plain = picture(8, 0.0, 0.0);
    let best = grain::measure(&[frame(&grainy, 8, Some(1.0))]).unwrap();
    let mixed =
        grain::measure(&[frame(&plain, 8, Some(30.0)), frame(&grainy, 8, Some(1.0))]).unwrap();
    assert_eq!(grain::encode(&best), grain::encode(&mixed));
    let mut invalid = frame(&plain, 8, None);
    invalid.planes[0].width = 0;
    assert!(grain::measure(&[invalid]).is_err());
    let mut bad = plain;
    bad[0][20] = f64::NAN;
    assert!(grain::measure(&[frame(&bad, 8, None)]).is_err());
}
#[test]
fn av1_model_round_trips_every_field_without_native_padding() {
    let planes = picture(8, 3.0, 0.35);
    let mut model = grain::measure(&[frame(&planes, 8, None)]).unwrap();
    model.grain_seed = 65531;
    model.flags.set_chroma_scaling_from_luma(1);
    model.cb_offset = 511;
    model.cr_offset = 400;
    model.ar_coeffs_cb_plus_128[4] = 17;
    let wire = grain::encode(&model);
    let restored: ash::vk::native::StdVideoAV1FilmGrain = grain::decode(&wire).unwrap();
    assert_eq!(wire, grain::encode(&restored));
    for n in 0..wire.len() {
        assert!(grain::decode(&wire[..n]).is_none());
    }
    let mut old = wire.clone();
    old[0] ^= 1;
    assert!(grain::decode(&old).is_none());
}

#[test]
fn sub_code_digital_residue_is_not_promoted_to_film_grain() {
    for depth in [8, 10] {
        let planes = picture(depth, 0.6, 0.0);
        let model = grain::measure(&[frame(&planes, depth, Some(2.0))]).unwrap();
        assert_eq!(
            (model.num_y_points, model.num_cb_points, model.num_cr_points),
            (0, 0, 0)
        );
    }
}
#[test]
fn amplitude_curve_retains_measured_grainless_brightness_bins() {
    let mut planes = picture(10, 2.5, 0.0);
    for y in 0..256 {
        for x in 0..256 {
            planes[0][y * 512 + x] = (40.0 + x as f64 * 160.0 / 512.0) * 4.0;
        }
    }
    let model = grain::measure(&[frame(&planes, 10, None)]).unwrap();
    assert!(model.point_y_scaling[..model.num_y_points as usize].contains(&0));
    assert!(
        model.point_y_scaling[..model.num_y_points as usize]
            .iter()
            .any(|s| *s > 0)
    );
}

#[test]
fn chroma_relation_is_measured_from_the_colocated_luma_residual() {
    let mut planes = picture(10, 2.5, 0.0);
    for p in 1..3 {
        for y in 0..128 {
            for x in 0..256 {
                let mut luma = 0.0;
                for dy in 0..2 {
                    for dx in 0..2 {
                        let sx = x * 2 + dx;
                        luma += planes[0][(y * 2 + dy) * 512 + sx]
                            - (40.0 + sx as f64 * 160.0 / 512.0) * 4.0;
                    }
                }
                planes[p][y * 256 + x] += 0.6 * luma / 4.0;
            }
        }
    }
    let model = grain::measure(&[frame(&planes, 10, None)]).unwrap();
    for coeff in [
        model.ar_coeffs_cb_plus_128[4],
        model.ar_coeffs_cr_plus_128[4],
    ] {
        let measured = (coeff as u8 as f64 - 128.0) / 128.0;
        assert!(
            (measured - 0.6).abs() < 0.15,
            "measured chroma relation={measured}"
        );
    }
}
