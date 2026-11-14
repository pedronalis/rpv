use rpv_image::restore::{Deband, deband};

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
