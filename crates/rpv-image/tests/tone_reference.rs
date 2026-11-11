use rpv_image::{Target, ToneMap, tone::*};
#[test]
fn compressed_white_and_black_are_exact() {
    for map in [ToneMap::Bt2390, ToneMap::Spline] {
        for peak in [100.0, 203.0, 600.0, 1000.0] {
            let c = Curve::new(map, 4000.0, Target::sdr(peak)).unwrap();
            assert!((c.map_nits(4000.0) - peak).abs() < 1e-6);
            assert!(c.map_nits(0.0).abs() < 1e-8);
        }
    }
}
#[test]
fn independent_minimum_5190_luminances_different_zero() {
    let mut equal = 0;
    for line in include_str!("fixtures/tone.csv").lines().skip(1) {
        let p: Vec<_> = line.split(',').collect();
        let map = if p[0] == "bt2390" {
            ToneMap::Bt2390
        } else {
            assert_eq!(p[0], "spline");
            ToneMap::Spline
        };
        let v: Vec<f64> = p[1..].iter().map(|s| s.parse().unwrap()).collect();
        let mut t = Target::sdr(v[1]);
        t.black_nits = v[2];
        let c = Curve::new(map, v[0], t).unwrap();
        let actual = c.map_nits(v[3]);
        assert!(
            actual.is_finite() && (actual - v[4]).abs() <= 1e-7_f64.max(v[4].abs() * 2e-10),
            "{line}: actual={actual}"
        );
        equal += 1;
    }
    assert!(equal >= 5190);
    eprintln!("tone: equal={equal}, different=0");
}
fn histogram(bin: usize) -> Vec<u32> {
    let mut h = vec![0; 256];
    h[bin] = 1000;
    h
}
#[test]
fn peak_percentile_time_smoothing_discontinuity_and_scene_cuts() {
    let config = PeakConfig::default();
    let mut s = PeakState::new(config).unwrap();
    let first = s.update(&histogram(160), 0, false).unwrap();
    assert!(first.reset);
    let mut h = histogram(170);
    h[255] = 1;
    let next = s.update(&h, 200_000_000, false).unwrap();
    assert!(!next.reset);
    assert!(next.measured_nits < 10000.0);
    let expected = next.measured_nits + (first.nits - next.measured_nits) * (-1.0_f64).exp();
    assert!((next.nits - expected).abs() < 1e-9);
    assert_eq!(s.update(&histogram(190), 200_000_000, false).unwrap(), next);
    assert!(s.update(&h, 0, false).unwrap().reset);
    assert!(s.update(&h, 1, true).unwrap().reset);
    let cut = s.update(&histogram(255), 2, false).unwrap();
    assert!(cut.reset);
    assert_eq!(cut.nits, 10000.0);
    let cut = s.update(&histogram(20), 3, false).unwrap();
    assert!(cut.reset);
    assert_eq!(cut.nits, cut.measured_nits);
    // Equal elapsed media time, independent of refresh/update frequency.
    let mut a = PeakState::new(config).unwrap();
    let mut b = a.clone();
    a.update(&histogram(160), 0, false).unwrap();
    b.update(&histogram(160), 0, false).unwrap();
    for i in 1..=60 {
        a.update(&histogram(170), i * 1_000_000_000 / 60, false)
            .unwrap();
    }
    let a = a.update(&histogram(170), 1_000_000_000, false).unwrap();
    let b = b.update(&histogram(170), 1_000_000_000, false).unwrap();
    assert!((a.nits - b.nits).abs() < 1e-9);
}
#[test]
fn monotone_curves_hlg_pq_pipeline_and_invalid_metadata() {
    use rpv_image::{ColorSpec, Range, color::Transform};
    for map in [ToneMap::Bt2390, ToneMap::Spline] {
        for peak in [100.0, 203.0, 600.0, 1000.0] {
            let mut target = Target::sdr(peak);
            target.black_nits = 0.005;
            let c = Curve::new(map, 4000.0, target).unwrap();
            let mut previous = 0.0;
            for i in 0..=10000 {
                let v = c.map_nits(i as f64 * 0.4);
                assert!(v + 1e-8 >= previous && v <= peak && v >= 0.005);
                previous = v;
            }
            for transfer in [16, 18] {
                let src = ColorSpec {
                    matrix: 9,
                    primaries: 9,
                    transfer,
                    range: Range::Limited,
                    chroma_location: None,
                    bit_depth: 10,
                };
                let tr = Transform::new(src, target).unwrap();
                for i in 0..=100 {
                    let linear = tr.decode_rgb([i as f64 / 100.0; 3]);
                    assert!(
                        tr.encode_rgb(linear.map(|n| c.map_nits(n)))
                            .iter()
                            .all(|x| x.is_finite())
                    );
                }
            }
        }
    }
    for bad in [0.0, -1.0, f64::NAN, f64::INFINITY, 10001.0] {
        assert!(Curve::from_hint(ToneMap::Bt2390, Some(bad), 1000.0, Target::sdr(203.0)).is_err());
    }
    assert!(Curve::from_hint(ToneMap::Bt2390, None, 1000.0, Target::sdr(203.0)).is_ok());
    let mut s = PeakState::new(PeakConfig::default()).unwrap();
    assert!(s.update(&[0; 256], 0, false).is_err());
    assert!(s.update(&[1; 4097], 0, false).is_err());
    assert!(s.update(&[u32::MAX; 256], 0, false).is_err());
    assert!(s.update(&histogram(160), i64::MIN, false).is_ok());
    assert!(s.update(&histogram(170), i64::MAX, false).is_ok());
    assert!(
        PeakState::new(PeakConfig {
            percentile: f64::NAN,
            ..PeakConfig::default()
        })
        .is_err()
    );
}
#[test]
fn no_expansion_and_dark_peak_remain_usable() {
    for source in [1.0, 10.0, 99.0, 100.0] {
        for map in [ToneMap::Bt2390, ToneMap::Spline] {
            let c = Curve::new(map, source, Target::sdr(203.0)).unwrap();
            assert!((c.map_nits(source) - source).abs() < 1e-8);
            assert!((c.map_nits(source / 2.0) - source / 2.0).abs() < 1e-7);
        }
    }
}
#[test]
fn limits_and_failed_updates_preserve_previous_peak() {
    for target in [
        Target::sdr(99.0),
        Target {
            black_nits: 0.101,
            ..Target::sdr(203.0)
        },
    ] {
        assert!(Curve::new(ToneMap::Bt2390, 1000.0, target).is_err());
    }
    for bad in [
        PeakConfig {
            bins: 1,
            ..PeakConfig::default()
        },
        PeakConfig {
            bins: 4097,
            ..PeakConfig::default()
        },
        PeakConfig {
            percentile: 0.49,
            ..PeakConfig::default()
        },
        PeakConfig {
            rise_seconds: 0.0,
            ..PeakConfig::default()
        },
        PeakConfig {
            fall_seconds: f64::INFINITY,
            ..PeakConfig::default()
        },
        PeakConfig {
            scene_cut_ratio: 1.0,
            ..PeakConfig::default()
        },
    ] {
        assert!(PeakState::new(bad).is_err());
    }
    let mut s = PeakState::new(PeakConfig::default()).unwrap();
    s.update(&histogram(160), 0, false).unwrap();
    let mut control = s.clone();
    assert!(s.update(&[0; 256], 123, false).is_err());
    assert_eq!(
        s.update(&histogram(170), 200_000_000, false).unwrap(),
        control.update(&histogram(170), 200_000_000, false).unwrap()
    );
}
#[test]
fn black_adaptation_is_continuous_through_dark_source_boundary() {
    for black in [0.005, 0.1] {
        let mut target = Target::sdr(203.0);
        target.black_nits = black;
        let values: [f64; 3] = [99.999, 100.0, 100.001].map(|peak| {
            Curve::new(ToneMap::Bt2390, peak, target)
                .unwrap()
                .map_nits(1.0)
        });
        assert!(
            (values[0] - values[1]).abs() < 1e-4 && (values[1] - values[2]).abs() < 1e-4,
            "{values:?}"
        );
        for peak in [1.0, 10.0, 99.0] {
            let c = Curve::new(ToneMap::Bt2390, peak, target).unwrap();
            let mut prev = black;
            for i in 0..=1000 {
                let v = c.map_nits(peak * i as f64 / 1000.0);
                assert!(v + 1e-8 >= prev);
                prev = v;
            }
            assert!((prev - peak).abs() < 1e-8);
        }
    }
}
#[test]
fn luminance_domain_keeps_neutral_equal_to_the_channel_curve_and_preserves_ratios() {
    let luma = [0.2126, 0.7152, 0.0722];
    for map in [ToneMap::Bt2390, ToneMap::Spline] {
        for black in [0.0, 0.05] {
            let target = Target {
                black_nits: black,
                ..Target::sdr(203.0)
            };
            let c = Curve::new(map, 1000.0, target).unwrap();
            for n in [0.5, 20.0, 150.0, 400.0, 999.0, 2000.0] {
                let out = c.map_luminance([n; 3], luma, None);
                for v in out {
                    assert!((v - c.map_nits(n)).abs() < 1e-9 * n.max(1.0), "{n} {v}");
                }
            }
            let rgb = [150.0, 60.0, 20.0];
            let out = c.map_luminance(rgb, luma, None);
            let above = out.map(|v| v - black);
            assert!((above[0] / above[1] - 2.5).abs() < 1e-9);
            assert!((above[1] / above[2] - 3.0).abs() < 1e-9);
        }
    }
}
#[test]
fn perceptual_gamut_compression_is_soft_hue_preserving_and_contains_the_source_gamut() {
    let luma = [0.2126, 0.7152, 0.0722];
    let to709 = [
        [1.6605, -0.5876, -0.0728],
        [-0.1246, 1.1329, -0.0083],
        [-0.0182, -0.1006, 1.1187],
    ];
    let limit = (0..3)
        .map(|j| saturation([to709[0][j], to709[1][j], to709[2][j]], luma).unwrap())
        .fold(1.0, f64::max);
    assert!(limit > 2.0);
    let g = Perceptual::new(limit).unwrap();
    assert!(Perceptual::new(1.0).is_none());
    assert!((g.compress_saturation(limit) - 1.0).abs() < 1e-12);
    assert_eq!(g.compress_saturation(0.5), 0.5);
    // Monotonic and continuous across the threshold.
    let mut last = 0.0;
    for i in 0..4000 {
        let s = i as f64 * limit / 3999.0;
        let v = g.compress_saturation(s);
        assert!(v >= last - 1e-15 && v - last < 2.0 * limit / 3999.0);
        last = v;
    }
    let primaries: [[f64; 3]; 3] = std::array::from_fn(|j| std::array::from_fn(|i| to709[i][j]));
    for primary in primaries {
        let out = g.apply(primary, luma);
        let y = |c: [f64; 3]| c[0] * luma[0] + c[1] * luma[1] + c[2] * luma[2];
        assert!((y(out) - y(primary)).abs() < 1e-12);
        assert!(out.iter().all(|&v| v > -1e-12), "{out:?}");
        // Same direction from gray: hue (dominant wavelength) is kept.
        let a = primary.map(|v| v - y(primary));
        let b = out.map(|v| v - y(out));
        let ratio = b[0] / a[0];
        assert!(
            ratio > 0.0
                && (b[1] - a[1] * ratio).abs() < 1e-12
                && (b[2] - a[2] * ratio).abs() < 1e-12
        );
    }
}
