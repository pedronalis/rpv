use rpv_image::restore::{clean, clean_qp::clean_qp, level};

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

fn noisy(n: usize, depth: u8) -> Vec<f64> {
    let max = f64::from((1_u32 << depth) - 1);
    let mut state = 0x9e3779b9_u32;
    (0..n)
        .map(|i| {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            let base = if i % 40 < 20 { 0.3 } else { 0.7 };
            (base + (f64::from(state >> 8) / 16777215.0 - 0.5) * 0.08) * max
        })
        .collect()
}

#[test]
fn uniform_qp_map_gives_exactly_clean_at_that_step() {
    // 40x24 samples, 16x16 blocks: a 3x2 map covers the picture past its edge.
    for depth in [8, 10] {
        let input = noisy(40 * 24, depth);
        for (step, strength) in [(6.5, 1.0), (16.0, 0.5), (40.0, 0.125), (0.0, 1.0)] {
            let expected = clean(&input, 40, 24, depth, step, strength).unwrap();
            let got = clean_qp(
                &input,
                40,
                24,
                depth,
                &[step; 6],
                [3, 2],
                16,
                &[strength; 6],
            )
            .unwrap();
            assert!(
                expected
                    .iter()
                    .zip(&got)
                    .all(|(a, b)| a.to_bits() == b.to_bits()),
                "{depth}/{step}/{strength}"
            );
        }
    }
}

#[test]
fn qp_map_is_sampled_between_block_centres_and_zero_steps_pass_through() {
    let input = noisy(64 * 16, 8);
    // Left block fine, right block coarse: output moves more on the right.
    let steps = [0.0, 0.0, 40.0, 40.0];
    let out = clean_qp(&input, 64, 16, 8, &steps, [4, 1], 16, &[1.0; 4]).unwrap();
    let moved = |range: std::ops::Range<usize>| -> f64 {
        (0..16)
            .flat_map(|y| range.clone().map(move |x| y * 64 + x))
            .map(|i| (input[i] - out[i]).abs())
            .sum()
    };
    assert_eq!(
        moved(0..16),
        0.0,
        "a zero step at the block centre passes through"
    );
    assert!(moved(48..64) > 0.0);
    // Between centres the step is interpolated: the block-edge columns are partly cleaned.
    let full = clean(&input, 64, 16, 8, 40.0, 1.0).unwrap();
    let full_moved: f64 = (0..16)
        .flat_map(|y| (24..40).map(move |x| y * 64 + x))
        .map(|i| (input[i] - full[i]).abs())
        .sum();
    assert!(moved(24..40) > 0.0 && moved(24..40) < full_moved);
    // Wrong map size, negative step, strength zero.
    assert!(clean_qp(&input, 64, 16, 8, &steps, [3, 1], 16, &[1.0; 4]).is_err());
    assert!(
        clean_qp(
            &input,
            64,
            16,
            8,
            &[-1.0, 0.0, 0.0, 0.0],
            [4, 1],
            16,
            &[1.0; 4]
        )
        .is_err()
    );
    assert_eq!(
        clean_qp(&input, 64, 16, 8, &steps, [4, 1], 16, &[0.0; 4]).unwrap(),
        input
    );
}

#[test]
fn qp_map_blocks_at_zero_strength_stay_untouched_away_from_the_transition() {
    let input = noisy(64 * 16, 8);
    let out = clean_qp(
        &input,
        64,
        16,
        8,
        &[40.0; 4],
        [4, 1],
        16,
        &[0.0, 0.0, 1.0, 1.0],
    )
    .unwrap();
    let moved = |range: std::ops::Range<usize>| -> f64 {
        (0..16)
            .flat_map(|y| range.clone().map(move |x| y * 64 + x))
            .map(|i| (input[i] - out[i]).abs())
            .sum()
    };
    assert_eq!(
        moved(0..24),
        0.0,
        "zero strength up to the last zero-strength block centre"
    );
    assert!(moved(24..40) > 0.0, "the transition is interpolated");
    let full = clean(&input, 64, 16, 8, 40.0, 1.0).unwrap();
    assert!((48..64).all(|x| (0..16).all(|y| out[y * 64 + x] == full[y * 64 + x])));
    assert!(clean_qp(&input, 64, 16, 8, &[40.0; 4], [4, 1], 16, &[1.0; 3]).is_err());
}
