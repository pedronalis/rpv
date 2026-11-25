use rpv_image::restore::dering;

fn random_plane(seed: &mut u32, n: usize, max: f64) -> Vec<f64> {
    (0..n)
        .map(|_| {
            *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (f64::from(*seed >> 8) / 16777215.0 * max).round()
        })
        .collect()
}

// Same Prewitt test as the reference, written independently for the band check.
fn edges(input: &[f64], w: usize, h: usize, scale: f64) -> Vec<bool> {
    let at = |x: i32, y: i32| {
        input[y.clamp(0, h as i32 - 1) as usize * w + x.clamp(0, w as i32 - 1) as usize]
    };
    (0..w * h)
        .map(|i| {
            let (x, y) = ((i % w) as i32, (i / w) as i32);
            let col = |dx: i32| at(x + dx, y - 1) + at(x + dx, y) + at(x + dx, y + 1);
            let row = |dy: i32| at(x - 1, y + dy) + at(x, y + dy) + at(x + 1, y + dy);
            let (gx, gy) = (col(-1) - col(1), row(-1) - row(1));
            (gx * gx + gy * gy).sqrt() > 60.0 * scale
        })
        .collect()
}

#[test]
fn edge_pixels_and_everything_outside_the_band_are_bit_exact() {
    let mut seed = 7;
    for depth in [8, 10] {
        let max = f64::from((1_u32 << depth) - 1);
        let (w, h) = (64, 48);
        // Smooth noise with a hard vertical stroke so that both regions exist.
        let mut input = random_plane(&mut seed, w * h, max / 16.0);
        for y in 0..h {
            for x in 30..34 {
                input[y * w + x] = max;
            }
        }
        for grain in [false, true] {
            let output = dering(&input, w as u32, h as u32, depth, grain).unwrap();
            let edge = edges(&input, w, h, f64::from(1_u32 << (depth - 8)));
            let (mut band, mut changed) = (0, 0);
            for y in 0..h {
                for x in 0..w {
                    let near = (-1..=1_i32).any(|dy| {
                        (-1..=1_i32).any(|dx| {
                            let (sx, sy) = (x as i32 + dx, y as i32 + dy);
                            (0..w as i32).contains(&sx)
                                && (0..h as i32).contains(&sy)
                                && edge[sy as usize * w + sx as usize]
                        })
                    });
                    let i = y * w + x;
                    if edge[i] || !near {
                        assert_eq!(input[i].to_bits(), output[i].to_bits(), "{depth} {x},{y}");
                    } else {
                        band += 1;
                        changed += usize::from(input[i] != output[i]);
                    }
                }
            }
            assert!(
                band > 0 && changed > 0,
                "{depth}: band {band} changed {changed}"
            );
        }
    }
}

#[test]
fn random_pixels_never_move_more_than_the_limit() {
    let mut seed = 0x1234_5678;
    for depth in [8, 10] {
        let scale = f64::from(1_u32 << (depth - 8));
        let max = 255.0 * scale;
        // Mostly flat with sparse strong spikes: the band is large and the cap binds.
        let mut input = random_plane(&mut seed, 96 * 96, 24.0 * scale);
        for (i, v) in input.iter_mut().enumerate() {
            if i % 7 == 0 {
                *v = max - *v;
            }
        }
        for grain in [false, true] {
            let output = dering(&input, 96, 96, depth, grain).unwrap();
            let (down, up) = if grain { (6.0, 2.0) } else { (12.0, 3.0) };
            let mut moved = 0;
            for (&a, &b) in input.iter().zip(&output) {
                assert!((0.0..=max).contains(&b));
                assert!(
                    b >= a - down * scale - 1e-9 && b <= a + up * scale + 1e-9,
                    "{depth}/{grain}: {a} -> {b}"
                );
                moved += usize::from(a != b);
            }
            assert!(moved > 0);
        }
    }
}

#[test]
fn ten_bit_equals_eight_bit_times_four() {
    let mut seed = 99;
    let input = random_plane(&mut seed, 80 * 60, 255.0);
    let wide: Vec<_> = input.iter().map(|v| v * 4.0).collect();
    for grain in [false, true] {
        let eight = dering(&input, 80, 60, 8, grain).unwrap();
        let ten = dering(&wide, 80, 60, 10, grain).unwrap();
        assert!(
            eight
                .iter()
                .zip(&ten)
                .all(|(a, b)| (a * 4.0 - b).abs() < 1e-9)
        );
        assert!(eight.iter().zip(&input).any(|(a, b)| a != b));
    }
}

#[test]
fn invalid_input_is_rejected() {
    let plane = vec![0.0; 16];
    assert!(dering(&plane, 4, 4, 12, false).is_err());
    assert!(dering(&plane, 4, 3, 8, false).is_err());
    assert!(dering(&plane, 0, 0, 8, false).is_err());
    let mut bad = plane.clone();
    bad[3] = 256.0;
    assert!(dering(&bad, 4, 4, 8, false).is_err());
    bad[3] = f64::NAN;
    assert!(dering(&bad, 4, 4, 8, false).is_err());
}

#[test]
fn real_x265_error_inside_the_band_drops() {
    let source = include_bytes!("fixtures/clean/source.y8");
    let decoded = include_bytes!("fixtures/clean/decoded.y8");
    let (w, h) = (192_usize, 96_usize);
    let input: Vec<_> = decoded.iter().map(|&v| f64::from(v)).collect();
    let output = dering(&input, w as u32, h as u32, 8, false).unwrap();
    // The band is measured on the decoded picture, as the filter sees it.
    let edge = edges(&input, w, h, 1.0);
    let (mut before, mut after, mut count) = (0.0, 0.0, 0);
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            let near = (-1..=1_i32).any(|dy| {
                (-1..=1_i32).any(|dx| {
                    let (sx, sy) = (x as i32 + dx, y as i32 + dy);
                    (0..w as i32).contains(&sx)
                        && (0..h as i32).contains(&sy)
                        && edge[sy as usize * w + sx as usize]
                })
            });
            if near && !edge[i] {
                let s = f64::from(source[i]);
                before += (input[i] - s).powi(2);
                after += (output[i] - s).powi(2);
                count += 1;
            }
        }
    }
    assert!(count > 0);
    eprintln!(
        "band pixels {count}: MSE {:.6} -> {:.6}",
        before / f64::from(count),
        after / f64::from(count)
    );
    assert!(after < before, "band error did not drop");
}
