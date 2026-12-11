use rpv_image::restore::{deblock, deblock_chroma, deblock_luma};

fn lcg(seed: &mut u32) -> f64 {
    *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
    f64::from(*seed >> 8) / 16777215.0 - 0.5
}

fn high_pass_kept(out: &[f64], src: &[f64], w: u32, h: u32) -> f64 {
    let hp = |p: &[f64]| -> Vec<f64> {
        let (wi, hi) = (w as i32, h as i32);
        let mut r = vec![0.0; p.len()];
        for y in 0..hi {
            for x in 0..wi {
                let mut sum = 0.0;
                for dy in -2..=2 {
                    for dx in -2..=2 {
                        let sx = (x + dx).clamp(0, wi - 1) as u32;
                        let sy = (y + dy).clamp(0, hi - 1) as u32;
                        sum += p[(sy * w + sx) as usize];
                    }
                }
                let at = (y as u32 * w + x as u32) as usize;
                r[at] = p[at] - sum / 25.0;
            }
        }
        r
    };
    let (a, b) = (hp(out), hp(src));
    a.iter().zip(&b).map(|(x, y)| x * y).sum::<f64>() / b.iter().map(|y| y * y).sum::<f64>()
}

#[test]
fn constant_linear_ramp_and_strong_edge_are_bit_exact_at_both_depths() {
    let (w, h) = (48_u32, 32_u32);
    for depth in [8_u8, 10] {
        let scale = f64::from(1_u32 << (depth - 8));
        let flat = vec![120.0 * scale; (w * h) as usize];
        let ramp: Vec<f64> = (0..h)
            .flat_map(|y| (0..w).map(move |x| (40.0 + f64::from(x) + 0.5 * f64::from(y)) * scale))
            .collect();
        let edge: Vec<f64> = (0..h)
            .flat_map(|_| (0..w).map(|x| if x < 24 { 40.0 * scale } else { 200.0 * scale }))
            .collect();
        for plane in [&flat, &ramp, &edge] {
            let ly = deblock_luma(plane, w, h, depth, &[0.0; 8]).unwrap();
            let lc = deblock_chroma(plane, w, h, depth).unwrap();
            assert!(
                ly.iter()
                    .zip(plane)
                    .all(|(a, b)| a.to_bits() == b.to_bits()),
                "luma moved clean picture at depth {depth}"
            );
            assert!(
                lc.iter()
                    .zip(plane)
                    .all(|(a, b)| a.to_bits() == b.to_bits()),
                "chroma moved clean picture at depth {depth}"
            );
        }
    }
}

#[test]
fn reduces_coherent_8x8_luma_and_4x4_chroma_block_steps_without_overshoot() {
    let (w, h) = (48_u32, 32_u32);
    for depth in [8_u8, 10] {
        let scale = f64::from(1_u32 << (depth - 8));
        // 8x8 luma checkerboard of 4-code steps (100 / 104).
        let input: Vec<f64> = (0..h)
            .flat_map(|y| {
                (0..w).map(move |x| (100.0 + 4.0 * f64::from(((x / 8) + (y / 8)) % 2)) * scale)
            })
            .collect();
        let out = deblock_luma(&input, w, h, depth, &[0.0; 8]).unwrap();
        // Check horizontal boundary between x=15 (100) and x=16 (104) at y=12 (middle of block).
        let p0 = out[(12 * w + 15) as usize] / scale;
        let q0 = out[(12 * w + 16) as usize] / scale;
        let new_step = (q0 - p0).abs();
        assert!(
            new_step < 1.5,
            "depth {depth}: expected 4-code 8x8 step to shrink < 1.5, got {new_step} ({p0} | {q0})"
        );
        assert!(
            out.iter()
                .all(|&v| v >= 100.0 * scale - 1e-9 && v <= 104.0 * scale + 1e-9),
            "deblock must never overshoot block range"
        );

        // 4x4 chroma step (3-code jump across x=8).
        let c_in: Vec<f64> = (0..16_u32)
            .flat_map(|_| (0..24_u32).map(|x| (128.0 + 3.0 * f64::from(x >= 8)) * scale))
            .collect();
        let c_out = deblock_chroma(&c_in, 24, 16, depth).unwrap();
        let cp0 = c_out[8 * 24 + 7] / scale;
        let cq0 = c_out[8 * 24 + 8] / scale;
        assert!(
            (cq0 - cp0).abs() < 1.2,
            "depth {depth}: chroma 4x4 step did not shrink ({cp0} | {cq0})"
        );
    }
}

#[test]
fn ten_bit_equals_eight_bit_times_four() {
    let (w, h) = (40_u32, 24_u32);
    let mut seed = 123_u32;
    let eight: Vec<f64> = (0..h)
        .flat_map(|y| {
            (0..w).map(move |x| {
                let base = 96.0 + 3.0 * f64::from((x / 8 + y / 8) % 2);
                base
            })
        })
        .map(|b| (b + lcg(&mut seed) * 1.5).clamp(0.0, 255.0))
        .collect();
    let ten: Vec<f64> = eight.iter().map(|v| v * 4.0).collect();
    let floor = [0.5, 0.8, 1.0, 1.2, 1.4, 1.0, 0.8, 0.5];
    let o8 = deblock_luma(&eight, w, h, 8, &floor).unwrap();
    let o10 = deblock_luma(&ten, w, h, 10, &floor).unwrap();
    assert!(
        o8.iter()
            .zip(&o10)
            .all(|(a, b)| (a * 4.0 - b).abs() < 1e-10)
    );
    assert!(o8.iter().zip(&eight).any(|(a, b)| (a - b).abs() > 0.1));
}

#[test]
fn flat_grain_survives_and_grainy_block_step_cleans_while_keeping_grain() {
    let (w, h) = (64_u32, 64_u32);
    let mut seed = 77_u32;
    let sigma = 1.8;
    let grain: Vec<f64> = (0..w * h)
        .map(|_| sigma * 12.0_f64.sqrt() * lcg(&mut seed))
        .collect();
    let flat_grainy: Vec<f64> = grain
        .iter()
        .map(|g| (128.0 + g).round().clamp(0.0, 255.0))
        .collect();
    let floor = [sigma; 8];
    let out_flat = deblock_luma(&flat_grainy, w, h, 8, &floor).unwrap();
    let kept_flat = high_pass_kept(&out_flat, &flat_grainy, w, h);
    assert!(
        kept_flat >= 0.98,
        "flat native grain must survive deblock (kept={kept_flat:.4})"
    );

    // Now add a coherent 4-code 8x8 block step underneath the same grain!
    let blocky_grainy: Vec<f64> = (0..h)
        .flat_map(|_| (0..w).map(move |x| 120.0 + 4.0 * f64::from((x / 8) % 2)))
        .zip(&grain)
        .map(|(b, g)| (b + g).round().clamp(0.0, 255.0))
        .collect();
    let out_blocky = deblock_luma(&blocky_grainy, w, h, 8, &floor).unwrap();
    // Measure mean seam jump across x=7|8, 23|24, 39|40, 55|56 (block rises +4)
    let mean_seam = |p: &[f64]| -> f64 {
        let mut s = 0.0;
        let mut c = 0.0;
        for &bx in &[8_u32, 24, 40, 56] {
            for y in 0..h {
                s += p[(y * w + bx) as usize] - p[(y * w + bx - 1) as usize];
                c += 1.0;
            }
        }
        s / c
    };
    let before = mean_seam(&blocky_grainy);
    let after = mean_seam(&out_blocky);
    assert!(
        after < before * 0.55,
        "coherent 8x8 block step under grain must drop significantly: {before:.2} -> {after:.2}"
    );
    // Pixel-level grain inside blocks (away from step) stays >= 95% intact!
    let kept_blocky = high_pass_kept(&out_blocky, &flat_grainy, w, h);
    assert!(
        kept_blocky >= 0.94,
        "native grain underneath 8x8 block step must survive (kept={kept_blocky:.4})"
    );
}

#[test]
fn invalid_parameters_and_inputs_are_rejected() {
    let ok = vec![100.0; 64];
    assert!(deblock(&ok, 8, 8, 12, 8, 12.0, &[0.0; 8]).is_err());
    assert!(deblock(&ok, 8, 8, 8, 6, 12.0, &[0.0; 8]).is_err());
    assert!(deblock(&ok, 8, 8, 8, 8, 0.0, &[0.0; 8]).is_err());
    assert!(deblock(&ok, 8, 7, 8, 8, 12.0, &[0.0; 8]).is_err());
    assert!(deblock(&ok, 8, 8, 8, 8, 12.0, &[-1.0; 8]).is_err());
    let mut bad = ok.clone();
    bad[5] = 256.0;
    assert!(deblock(&bad, 8, 8, 8, 8, 12.0, &[0.0; 8]).is_err());
    bad[5] = f64::NAN;
    assert!(deblock(&bad, 8, 8, 8, 8, 12.0, &[0.0; 8]).is_err());
}
