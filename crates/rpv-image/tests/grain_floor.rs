use rpv_image::restore::grain::{self, Frame, Plane};

fn noise(seed: &mut u32) -> f64 {
    *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
    f64::from(*seed >> 8) / f64::from(1_u32 << 24) - 0.5
}
/// Picture of horizontal brightness stripes, each `bands` rows tall region carrying
/// uniform noise of the given amplitude (sigma = amplitude / sqrt(12)).
fn picture(width: usize, height: usize, rows: &[(f64, f64)]) -> Vec<f64> {
    let mut seed = 7;
    let band = height / rows.len();
    (0..width * height)
        .map(|at| {
            let (level, amplitude) = rows[(at / width / band).min(rows.len() - 1)];
            (level + amplitude * noise(&mut seed)).clamp(0.0, 255.0)
        })
        .collect()
}
fn frame<'a>(y: &'a [f64], c: &'a [f64], w: usize, h: usize, depth: u8) -> Frame<'a> {
    let plane = |data, width, height| Plane {
        data,
        width,
        height,
    };
    Frame {
        planes: [
            plane(y, w, h),
            plane(c, w.div_ceil(2), h.div_ceil(2)),
            plane(c, w.div_ceil(2), h.div_ceil(2)),
        ],
        depth,
        quantizer_step: None,
    }
}

#[test]
fn bins_hold_the_median_texture_of_their_brightness() {
    let (w, h) = (256, 256);
    // Bins 1 (codes 32-63), 3 and 5 are present; the rest take the nearest measured bin.
    let rows = [(40.0, 3.0), (110.0, 6.0), (170.0, 9.0), (170.0, 9.0)];
    let y = picture(w, h, &rows);
    let c = vec![128.0; (w / 2) * (h / 2)];
    let floor = grain::floor(&[frame(&y, &c, w, h, 8)]).unwrap();
    let sigma = |a: f64| a / 12_f64.sqrt();
    for (bin, want) in [(1, sigma(3.0)), (3, sigma(6.0)), (5, sigma(9.0))] {
        assert!(
            (floor[bin] - want).abs() < 0.12 * want,
            "bin {bin}: {} vs {want}",
            floor[bin]
        );
    }
    // Nearest measured bin, the lower one on a tie: bin 2 sits between 1 and 3, bin 4 between 3 and 5.
    assert_eq!(floor[0], floor[1]);
    assert_eq!(floor[2], floor[1]);
    assert_eq!(floor[4], floor[3]);
    assert_eq!(floor[6], floor[5]);
    assert_eq!(floor[7], floor[5]);
}
#[test]
fn ten_bit_codes_are_reported_in_eight_bit_units() {
    let (w, h) = (256, 256);
    let rows = [(120.0, 6.0)];
    let y8 = picture(w, h, &rows);
    let y10: Vec<f64> = y8.iter().map(|v| v * 4.0).collect();
    let c = vec![128.0; (w / 2) * (h / 2)];
    let c10 = vec![512.0; (w / 2) * (h / 2)];
    let a = grain::floor(&[frame(&y8, &c, w, h, 8)]).unwrap();
    let b = grain::floor(&[frame(&y10, &c10, w, h, 10)]).unwrap();
    for (a, b) in a.iter().zip(b) {
        assert!((a - b).abs() < 1e-9);
    }
}
#[test]
fn a_bin_with_fewer_than_three_patches_is_filled_and_no_patch_gives_zeros() {
    let (w, h) = (256, 256);
    let c = vec![128.0; (w / 2) * (h / 2)];
    // Only 2 patches in the dark bin: 32 x 16 pixels, rest bright.
    let mut y = picture(w, h, &[(180.0, 6.0)]);
    for row in 0..16 {
        for x in 0..32 {
            y[row * w + x] = 40.0 + 3.0 * ((row + x) % 2) as f64;
        }
    }
    let floor = grain::floor(&[frame(&y, &c, w, h, 8)]).unwrap();
    assert!(floor[5] > 1.0);
    assert!(floor.iter().all(|v| *v == floor[5]), "{floor:?}");
    // A picture too small to hold a single patch, and a picture of only black, measure nothing.
    let tiny = vec![100.0; 8 * 8];
    let tc = vec![128.0; 16];
    assert_eq!(
        grain::floor(&[frame(&tiny, &tc, 8, 8, 8)]).unwrap(),
        [0.0; 8]
    );
    let black = vec![0.0; w * h];
    assert_eq!(
        grain::floor(&[frame(&black, &c, w, h, 8)]).unwrap(),
        [0.0; 8]
    );
    assert_eq!(grain::floor(&[]).unwrap(), [0.0; 8]);
}

#[test]
fn joint_measurement_matches_separate_model_bytes_and_floor_bits() {
    let (w, h) = (128, 64);
    let luma = picture(w, h, &[(44.0, 7.0), (109.0, 12.0)]);
    let chroma = picture(w / 2, h / 2, &[(128.0, 8.0)]);
    let smooth = picture(w, h, &[(44.0, 0.0), (109.0, 0.0)]);
    let mut good = frame(&luma, &chroma, w, h, 8);
    good.quantizer_step = Some(2.0);
    let mut worse = frame(&smooth, &chroma, w, h, 8);
    worse.quantizer_step = Some(3.0);
    let frames = [worse, good];

    let expected_model = grain::measure(&frames).unwrap();
    let expected_floor = grain::floor(&frames).unwrap();
    let (model, floor) = grain::measure_with_floor(&frames).unwrap();
    assert!(expected_model.num_y_points > 0);
    assert!(expected_floor[3] > expected_floor[1] && expected_floor[1] > 0.0);
    assert_eq!(grain::encode(&model), grain::encode(&expected_model));
    assert_eq!(floor.map(f64::to_bits), expected_floor.map(f64::to_bits));
}
