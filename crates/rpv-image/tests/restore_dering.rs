use rpv_image::restore::{dering, dering_chroma};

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
                    let near = (-3..=3_i32).any(|dy| {
                        (-3..=3_i32).any(|dx| {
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
            let (down, up) = if grain { (8.0, 6.0) } else { (12.0, 10.0) };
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

#[test]
fn cleans_dark_mosquito_speck_beside_dark_stroke_and_beats_3px_ring_error() {
    // Dark vertical stroke (20) on bright background (180) with a dark mosquito speck (166)
    // immediately beside the stroke: including the stroke in the 3x3 mean pulled db negative while
    // dm was positive, canceling cleanup; edge exclusion cleans it cleanly.
    let (w, h) = (32_usize, 16_usize);
    let mut input = vec![180.0; w * h];
    for y in 0..h {
        for x in 14..=16 {
            input[y * w + x] = 20.0;
        }
    }
    // Place dark mosquito speck at x = 18 (distance 1 from stroke edge at x = 17).
    input[8 * w + 18] = 166.0;
    let out = dering(&input, w as u32, h as u32, 8, false).unwrap();
    assert!(
        out[8 * w + 18] > 173.0 && out[8 * w + 18] <= 180.0,
        "dark mosquito speck beside dark stroke must move toward 180, got {}",
        out[8 * w + 18]
    );
    // Stroke itself remains bit-exact.
    assert_eq!(out[8 * w + 15].to_bits(), input[8 * w + 15].to_bits());

    // Real x265 fixture: 3-pixel band MSE must drop by at least 30% (was ~18% before v2).
    let source = include_bytes!("fixtures/clean/source.y8");
    let decoded = include_bytes!("fixtures/clean/decoded.y8");
    let (fw, fh) = (192_usize, 96_usize);
    let f_in: Vec<_> = decoded.iter().map(|&v| f64::from(v)).collect();
    let f_out = dering(&f_in, fw as u32, fh as u32, 8, false).unwrap();
    let edge = edges(&f_in, fw, fh, 1.0);
    let (mut before, mut after, mut count) = (0.0, 0.0, 0);
    for y in 0..fh {
        for x in 0..fw {
            let i = y * fw + x;
            let near3 = (-3..=3_i32).any(|dy| {
                (-3..=3_i32).any(|dx| {
                    let (sx, sy) = (x as i32 + dx, y as i32 + dy);
                    (0..fw as i32).contains(&sx)
                        && (0..fh as i32).contains(&sy)
                        && edge[sy as usize * fw + sx as usize]
                })
            });
            if near3 && !edge[i] {
                let s = f64::from(source[i]);
                before += (f_in[i] - s).powi(2);
                after += (f_out[i] - s).powi(2);
                count += 1;
            }
        }
    }
    let mse_before = before / f64::from(count);
    let mse_after = after / f64::from(count);
    assert!(
        mse_after < mse_before * 0.70,
        "3-px band MSE must drop >30%: {mse_before:.3} -> {mse_after:.3}"
    );
}

#[test]
fn chroma_dering_cleans_mosquito_without_bleeding_across_stroke_edge() {
    let (w, h) = (32_usize, 16_usize);
    let (cw, ch) = (w / 2, h / 2);
    let mut luma = vec![180.0; w * h];
    for y in 0..h {
        for x in 14..=16 {
            luma[y * w + x] = 20.0;
        }
    }
    let mut chroma = vec![140.0; cw * ch];
    for y in 0..ch {
        for x in 0..7 {
            chroma[y * cw + x] = 80.0;
        }
        chroma[y * cw + 7] = 110.0;
        chroma[y * cw + 8] = 110.0;
    }
    // Mosquito speck on the bright side (cx = 9, beside chroma stroke at cx = 8).
    chroma[4 * cw + 9] = 128.0;
    let out = dering_chroma(&chroma, &luma, w as u32, h as u32, 8, false).unwrap();
    assert!(
        out[4 * cw + 9] > 134.0 && out[4 * cw + 9] <= 140.0,
        "chroma mosquito beside stroke must move toward 140, got {}",
        out[4 * cw + 9]
    );
    // Stroke chroma sample itself and far flat chroma stay bit-exact.
    assert_eq!(out[4 * cw + 8].to_bits(), chroma[4 * cw + 8].to_bits());
    assert_eq!(out[4 * cw + 14].to_bits(), chroma[4 * cw + 14].to_bits());
}

#[test]
fn monotonic_luma_and_chroma_ramps_beside_edges_remain_bit_exact() {
    // Smooth anti-aliased transition beside a strong stroke: excluding edge neighbors from
    // the 3x3 window must never pull a monotonic ramp pixel away from the stroke.
    let (w, h) = (24_usize, 16_usize);
    let mut luma = vec![0.0; w * h];
    for y in 0..h {
        for x in 0..w {
            luma[y * w + x] = match x {
                0..=8 => 32.0,
                9 => 47.0, // monotonic ramp shoulder beside the edge at x=10
                10 => 64.0,
                11 => 140.0,
                _ => 180.0,
            };
        }
    }
    let out_y = dering(&luma, w as u32, h as u32, 8, false).unwrap();
    assert_eq!(
        out_y[8 * w + 9].to_bits(),
        luma[8 * w + 9].to_bits(),
        "monotonic luma ramp shoulder beside edge must stay bit-exact, got {}",
        out_y[8 * w + 9]
    );

    // Monotonic chroma color ramp across a luma stroke (like an iris or flower boundary).
    let (cw, ch) = (w / 2, h / 2);
    let mut chroma = vec![0.0; cw * ch];
    for cy in 0..ch {
        for cx in 0..cw {
            chroma[cy * cw + cx] = 160.0 - 14.0 * cx as f64;
        }
    }
    let out_c = dering_chroma(&chroma, &luma, w as u32, h as u32, 8, false).unwrap();
    for cy in 1..ch - 1 {
        for cx in 1..cw - 1 {
            let idx = cy * cw + cx;
            assert_eq!(
                out_c[idx].to_bits(),
                chroma[idx].to_bits(),
                "monotonic chroma ramp shifted at ({cx},{cy}): {} -> {}",
                chroma[idx],
                out_c[idx]
            );
        }
    }
}
