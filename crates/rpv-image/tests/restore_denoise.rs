use rpv_image::restore::denoise;

fn random_plane(seed: &mut u32, n: usize, max: f64) -> Vec<f64> {
    (0..n)
        .map(|_| {
            *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (f64::from(*seed >> 8) / 16777215.0 * max).round()
        })
        .collect()
}

fn variance(values: &[f64]) -> f64 {
    let mean = values.iter().sum::<f64>() / values.len() as f64;
    values.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / values.len() as f64
}

#[test]
fn random_pixels_never_move_more_than_the_limit() {
    let mut seed = 0x1234_5678;
    for depth in [8, 10] {
        let scale = f64::from(1_u32 << (depth - 8));
        let max = 255.0 * scale;
        // Full-range noise and a mostly flat picture with spikes: the cap binds in both.
        let mut spikes = random_plane(&mut seed, 96 * 96, 6.0 * scale);
        for (i, v) in spikes.iter_mut().enumerate() {
            if i % 5 == 0 {
                *v = max - *v;
            }
        }
        for input in [random_plane(&mut seed, 96 * 96, max), spikes] {
            let output = denoise(&input, 96, 96, depth).unwrap();
            let mut moved = 0;
            for (&a, &b) in input.iter().zip(&output) {
                assert!((0.0..=max).contains(&b));
                assert!((b - a).abs() <= 2.0 * scale + 1e-9, "{depth}: {a} -> {b}");
                moved += usize::from(a != b);
            }
            assert!(moved > 0);
        }
    }
}

#[test]
fn a_flat_picture_is_unchanged() {
    for (depth, code) in [
        (8, 0.0),
        (8, 77.0),
        (8, 255.0),
        (10, 0.0),
        (10, 301.0),
        (10, 1023.0),
    ] {
        let input = vec![code; 40 * 30];
        let output = denoise(&input, 40, 30, depth).unwrap();
        assert!(input.iter().zip(&output).all(|(a, b)| (a - b).abs() < 1e-9));
    }
}

#[test]
fn small_noise_on_a_flat_picture_loses_variance() {
    let mut seed = 5;
    for depth in [8, 10] {
        let scale = f64::from(1_u32 << (depth - 8));
        let base = 100.0 * scale;
        let noise = random_plane(&mut seed, 80 * 60, 2.0);
        // Plus or minus one eight-bit code.
        let input: Vec<_> = noise.iter().map(|n| base + (n - 1.0) * scale).collect();
        let output = denoise(&input, 80, 60, depth).unwrap();
        let (before, after) = (variance(&input), variance(&output));
        eprintln!("depth {depth}: variance {before:.4} -> {after:.4}");
        assert!(before > 0.0 && after < before * 0.7, "{before} -> {after}");
    }
}

#[test]
fn a_hard_edge_keeps_its_position_and_height_within_the_limit() {
    for depth in [8, 10] {
        let scale = f64::from(1_u32 << (depth - 8));
        let (w, h) = (48, 24);
        let (low, high) = (80.0 * scale, 120.0 * scale);
        let input: Vec<_> = (0..w * h)
            .map(|i| if i % w < w / 2 { low } else { high })
            .collect();
        let output = denoise(&input, w as u32, h as u32, depth).unwrap();
        for (i, (&a, &b)) in input.iter().zip(&output).enumerate() {
            assert!((a - b).abs() <= 2.0 * scale + 1e-9);
            // The step of 40 codes is far above the filter strength: nothing leaks over.
            assert!(
                (a - b).abs() < 1e-6,
                "{depth} {} {}: {a} -> {b}",
                i % w,
                i / w
            );
            assert_eq!(b > (low + high) / 2.0, i % w >= w / 2);
        }
    }
}

#[test]
fn ten_bit_equals_eight_bit_times_four() {
    let mut seed = 99;
    let input = random_plane(&mut seed, 80 * 60, 255.0);
    let wide: Vec<_> = input.iter().map(|v| v * 4.0).collect();
    let eight = denoise(&input, 80, 60, 8).unwrap();
    let ten = denoise(&wide, 80, 60, 10).unwrap();
    assert!(
        eight
            .iter()
            .zip(&ten)
            .all(|(a, b)| (a * 4.0 - b).abs() < 1e-9)
    );
    assert!(eight.iter().zip(&input).any(|(a, b)| a != b));
}

#[test]
fn invalid_input_is_rejected() {
    let plane = vec![0.0; 16];
    assert!(denoise(&plane, 4, 4, 12).is_err());
    assert!(denoise(&plane, 4, 3, 8).is_err());
    assert!(denoise(&plane, 0, 0, 8).is_err());
    let mut bad = plane.clone();
    bad[3] = 256.0;
    assert!(denoise(&bad, 4, 4, 8).is_err());
    bad[3] = f64::NAN;
    assert!(denoise(&bad, 4, 4, 8).is_err());
}

#[test]
fn real_x265_error_falls_in_flat_regions_and_the_total_does_not_grow() {
    let source = include_bytes!("fixtures/clean/source.y8");
    let decoded = include_bytes!("fixtures/clean/decoded.y8");
    let (w, h) = (192_usize, 96_usize);
    let input: Vec<_> = decoded.iter().map(|&v| f64::from(v)).collect();
    let output = denoise(&input, w as u32, h as u32, 8).unwrap();
    // Flat: the 5x5 neighbourhood of the decoded picture spans at most 6 codes.
    let flat = |x: usize, y: usize| {
        let (mut lo, mut hi) = (f64::MAX, f64::MIN);
        for dy in -2_i32..=2 {
            for dx in -2_i32..=2 {
                let sx = (x as i32 + dx).clamp(0, w as i32 - 1) as usize;
                let sy = (y as i32 + dy).clamp(0, h as i32 - 1) as usize;
                lo = lo.min(input[sy * w + sx]);
                hi = hi.max(input[sy * w + sx]);
            }
        }
        hi - lo <= 6.0
    };
    let (mut before, mut after, mut count) = (0.0, 0.0, 0);
    let (mut total_before, mut total_after) = (0.0, 0.0);
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            let s = f64::from(source[i]);
            total_before += (input[i] - s).powi(2);
            total_after += (output[i] - s).powi(2);
            if flat(x, y) {
                before += (input[i] - s).powi(2);
                after += (output[i] - s).powi(2);
                count += 1;
            }
        }
    }
    let n = (w * h) as f64;
    eprintln!(
        "flat pixels {count}: MSE {:.6} -> {:.6}; whole picture MSE {:.6} -> {:.6}",
        before / f64::from(count),
        after / f64::from(count),
        total_before / n,
        total_after / n
    );
    assert!(count > 0);
    assert!(after < before, "flat-region error did not drop");
    assert!(total_after <= total_before, "total error grew");
}
