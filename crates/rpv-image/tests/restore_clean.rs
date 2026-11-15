use rpv_image::restore::{clean, level};

#[test]
fn zero_strength_is_bit_exact_at_both_depths() {
    for depth in [8, 10] {
        let input: Vec<_> = (0..256).map(|i| f64::from(i << (depth - 8))).collect();
        let output = clean(&input, 16, 16, depth, 64.0, 0.0).unwrap();
        assert!(
            input
                .iter()
                .zip(output)
                .all(|(a, b)| a.to_bits() == b.to_bits())
        );
    }
}

#[test]
fn strength_and_step_scale_the_filter_and_ten_bit_codes_scale_by_four() {
    let input = vec![
        100.0, 104.0, 100.0, 104.0, 120.0, 104.0, 100.0, 104.0, 100.0,
    ];
    let low = clean(&input, 3, 3, 8, 2.0, 1.0).unwrap();
    assert_eq!(low[4], 120.0);
    let full = clean(&input, 3, 3, 8, 64.0, 1.0).unwrap();
    let half = clean(&input, 3, 3, 8, 64.0, 0.5).unwrap();
    assert!(full[4] < half[4] && half[4] < input[4]);
    let ten = clean(
        &input.iter().map(|v| v * 4.0).collect::<Vec<_>>(),
        3,
        3,
        10,
        64.0,
        1.0,
    )
    .unwrap();
    assert!(
        full.iter()
            .zip(ten)
            .all(|(a, b)| (a * 4.0 - b).abs() < 1e-12)
    );
    assert!(clean(&input, 3, 3, 12, 64.0, 1.0).is_err());
    for (step, strength) in [(f64::NAN, 1.0), (1.0, f64::NAN), (-1.0, 1.0), (1.0, 1.01)] {
        assert!(clean(&input, 3, 3, 8, step, strength).is_err());
    }
}

#[test]
fn random_pixels_never_move_more_than_a_quarter_quantizer_step() {
    let mut state = 0x12345678_u32;
    for depth in [8, 10] {
        let max = f64::from((1_u32 << depth) - 1);
        let input: Vec<_> = (0..4096)
            .map(|_| {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                f64::from(state >> 8) / 16777215.0 * max
            })
            .collect();
        for step in [0.0, 0.1, 1.0, 16.0, 64.0, 256.0] {
            for strength in [0.0, 0.125, 0.5, 1.0] {
                let output = clean(&input, 64, 64, depth, step, strength).unwrap();
                let limit = 0.25 * step * f64::from(1_u32 << (depth - 8)) * strength;
                for (&a, &b) in input.iter().zip(&output) {
                    assert!(
                        (a - b).abs() <= limit + 1e-12,
                        "{depth}/{step}/{strength}: {a} -> {b}"
                    );
                    assert!((0.0..=max).contains(&b));
                }
            }
        }
    }
}

#[test]
fn real_x265_reduces_stroke_ringing_without_increasing_texture_error() {
    let source = include_bytes!("fixtures/clean/source.y8");
    let decoded = include_bytes!("fixtures/clean/decoded.y8");
    assert_eq!(source.len(), 192 * 96);
    assert_eq!(decoded.len(), source.len());
    let input: Vec<_> = decoded.iter().map(|&v| f64::from(v)).collect();
    let q = level::Quantizer::h26x(level::Codec::Hevc, 40);
    let output = clean(&input, 192, 96, 8, q.step, level::force(Some(q))).unwrap();
    let mse = |values: &[f64], region: usize| {
        let mut error = 0.0;
        let mut count = 0;
        for y in 4..92 {
            for x in 4..188 {
                let selected = match region {
                    0 => {
                        x < 60
                            && ((x as i32 - 24).abs() <= 4
                                || (x as i32 - (8 + y as i32 / 2)).abs() <= 4)
                    }
                    1 => (68..124).contains(&x),
                    _ => x >= 132,
                };
                if selected {
                    error += (values[y * 192 + x] - f64::from(source[y * 192 + x])).powi(2);
                    count += 1;
                }
            }
        }
        assert!(count > 0);
        error / f64::from(count)
    };
    for region in 0..3 {
        let before = mse(&input, region);
        let after = mse(&output, region);
        eprintln!("region {region}: MSE {before:.9} -> {after:.9}");
        if region == 0 {
            assert!(after < before, "stroke ringing did not improve");
        } else {
            assert!(after <= before, "smooth/texture error increased");
        }
    }
    assert!(output.iter().zip(input).any(|(a, b)| (a - b).abs() > 0.0));
}
