use rpv_image::restore::{Deband, deband, deband_masked, detail_mask, detail_mask_chroma};

fn filter() -> Deband {
    Deband {
        grain: 0.0,
        ..Deband::default()
    }
}

#[test]
fn quantized_ramps_halve_the_largest_band_step() {
    // Ensemble profile measures banding independently of per-pixel random noise.
    for band in [24, 32, 48, 64] {
        let (w, h) = (band * 8, 256);
        let input: Vec<_> = (0..w * h).map(|i| 80.0 + (i % w / band) as f64).collect();
        let output = deband(&input, w, h, 8, 0x123456789, filter()).unwrap();
        let profile: Vec<_> = (0..w)
            .map(|x| (0..h).map(|y| output[(y * w + x) as usize]).sum::<f64>() / h as f64)
            .collect();
        let step = profile
            .windows(2)
            .map(|p| (p[1] - p[0]).abs())
            .fold(0.0, f64::max);
        assert!(step <= 0.5, "band {band}, step {step}");
    }
}

#[test]
fn strong_edge_is_bit_exact() {
    let input: Vec<_> = (0..128 * 64)
        .map(|i| if i % 128 < 64 { 64.0 } else { 192.0 })
        .collect();
    let output = deband(&input, 128, 64, 8, 19, filter()).unwrap();
    assert_eq!(input, output);
}

#[test]
fn strong_texture_is_bit_exact() {
    let input: Vec<_> = (0..128 * 64)
        .map(|i| {
            if (i % 128 + i / 128) % 2 == 0 {
                64.0
            } else {
                192.0
            }
        })
        .collect();
    assert_eq!(input, deband(&input, 128, 64, 8, 19, filter()).unwrap());
}

#[test]
fn seed_is_deterministic_and_grain_is_bounded_in_code_units() {
    let input = vec![512.0; 128 * 64];
    let a = deband(&input, 128, 64, 10, 0x987654321, Deband::default()).unwrap();
    assert_eq!(
        a,
        deband(&input, 128, 64, 10, 0x987654321, Deband::default()).unwrap()
    );
    assert_ne!(
        a,
        deband(&input, 128, 64, 10, 8, Deband::default()).unwrap()
    );
    assert!(a.iter().all(|v| (v - 512.0).abs() <= 4.0 * 1023.0 / 2000.0));
    assert!(a.iter().any(|&v| v != 512.0));
}

#[test]
fn verified_defaults_hdr_grain_and_disabled_identity() {
    assert_eq!(
        Deband::default(),
        Deband {
            iterations: 1,
            threshold: 3.0,
            radius: 16.0,
            grain: 4.0
        }
    );
    assert_eq!(Deband::for_transfer(16).grain, 0.0);
    assert_eq!(Deband::for_transfer(18).grain, 0.0);
    assert_eq!(Deband::for_transfer(1).grain, 4.0);
    let input = vec![0.0, 1.0, 512.0, 1023.0];
    let off = Deband {
        iterations: 0,
        grain: 0.0,
        ..Deband::default()
    };
    assert_eq!(input, deband(&input, 2, 2, 10, 0, off).unwrap());
    assert_eq!(
        vec![0.0; 4],
        deband(&[0.0; 4], 2, 2, 10, 0, Deband::default()).unwrap()
    );
}

#[test]
fn invalid_plane_parameters_and_depth_are_rejected() {
    assert!(deband(&[0.0], 2, 1, 8, 0, filter()).is_err());
    assert!(deband(&[f64::NAN], 1, 1, 8, 0, filter()).is_err());
    assert!(deband(&[256.0], 1, 1, 8, 0, filter()).is_err());
    assert!(deband(&[0.0], 1, 1, 12, 0, filter()).is_err());
    assert!(
        deband(
            &[0.0],
            1,
            1,
            8,
            0,
            Deband {
                radius: f64::INFINITY,
                ..filter()
            }
        )
        .is_err()
    );
}

fn texture(w: u32, h: u32, base: f64, span: u32, depth_scale: f64) -> Vec<f64> {
    let mut state = 0x2545f491_u32;
    (0..w * h)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (base + f64::from(state % (span + 1))) * depth_scale
        })
        .collect()
}

#[test]
fn detail_mask_leaves_a_low_amplitude_texture_untouched() {
    // Four-code texture: today's deband (with its default grain) moves it.
    for (depth, scale) in [(8, 1.0), (10, 4.0)] {
        let (w, h) = (96, 64);
        let input = texture(w, h, 100.0, 4, scale);
        let mask = detail_mask(&input, w, h, depth).unwrap();
        assert!(mask.iter().all(|&m| m), "depth {depth}");
        let today = deband(&input, w, h, depth, 77, Deband::default()).unwrap();
        assert_ne!(input, today);
        let masked = deband_masked(&input, w, h, depth, 77, Deband::default(), &mask).unwrap();
        assert_eq!(input, masked);
    }
}

#[test]
fn banded_gradient_is_debanded_exactly_as_today() {
    for (depth, step) in [(8, 1.0), (10, 4.0)] {
        for band in [24, 48] {
            let (w, h) = (band * 8, 128);
            let input: Vec<_> = (0..w * h)
                .map(|i| (80.0 + (i % w / band) as f64) * step)
                .collect();
            let mask = detail_mask(&input, w, h, depth).unwrap();
            assert!(mask.iter().all(|&m| !m));
            for params in [filter(), Deband::default()] {
                let today = deband(&input, w, h, depth, 0x5eed, params).unwrap();
                let masked = deband_masked(&input, w, h, depth, 0x5eed, params, &mask).unwrap();
                assert_eq!(today, masked);
                let none = vec![false; input.len()];
                assert_eq!(
                    today,
                    deband_masked(&input, w, h, depth, 0x5eed, params, &none).unwrap()
                );
            }
        }
    }
}

#[test]
fn mixed_plane_debands_the_ramp_and_keeps_the_texture() {
    let (w, h) = (256, 96);
    let noise = texture(w, h, 100.0, 4, 1.0);
    let input: Vec<_> = (0..w * h)
        .map(|i| {
            let x = i % w;
            if x < 128 {
                60.0 + (x / 32) as f64
            } else {
                noise[i as usize]
            }
        })
        .collect();
    let mask = detail_mask(&input, w, h, 8).unwrap();
    let today = deband(&input, w, h, 8, 3, Deband::default()).unwrap();
    let out = deband_masked(&input, w, h, 8, 3, Deband::default(), &mask).unwrap();
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) as usize;
            if x < 120 {
                assert_eq!(out[i], today[i], "ramp {x},{y}");
            } else if x >= 130 {
                assert_eq!(out[i], input[i], "texture {x},{y}");
            }
        }
    }
    // The chroma grid inherits detail from any of its 2x2 luma pixels.
    let chroma = detail_mask_chroma(&mask, w, h).unwrap();
    assert_eq!(chroma.len(), 128 * 48);
    assert!(chroma[(10 * 128 + 70) as usize] && !chroma[(10 * 128 + 50) as usize]);
}

#[test]
fn detail_mask_rejects_bad_input() {
    assert!(detail_mask(&[0.0], 2, 1, 8).is_err());
    assert!(detail_mask(&[300.0], 1, 1, 8).is_err());
    assert!(detail_mask(&[0.0], 1, 1, 9).is_err());
    assert!(deband_masked(&[0.0; 4], 2, 2, 8, 0, filter(), &[false; 3]).is_err());
    assert!(detail_mask_chroma(&[false; 3], 2, 2).is_err());
}
