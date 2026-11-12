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
fn ipt_domain_matches_an_independent_libplacebo_model() {
    // Expected values from a separate numpy port of libplacebo v7's
    // pl_shader_color_map (IPT, BT.2390 on I, hull gain), clipped to [0, 203].
    let ipt = Ipt::new(1).unwrap();
    for (rgb, peak, expected) in [
        (
            [1000.0, 200.0, 50.0],
            10000.0,
            [203.0, 92.675_69, 24.253_04],
        ),
        ([5.0, 40.0, 300.0], 1000.0, [5.0, 40.0, 203.0]),
        ([80.0, 80.0, 80.0], 4000.0, [73.279_97; 3]),
        // Super-white blue: cones above 10000 nits keep the hue; clamping
        // them turned it pure cyan [0, 203, 203].
        ([0.0, 3000.0, 60000.0], 10000.0, [0.0, 109.314_37, 203.0]),
    ] {
        let c = Curve::new(ToneMap::Bt2390, peak, Target::sdr(203.0)).unwrap();
        let out = c.map_ipt(rgb, &ipt);
        for (a, b) in out.iter().zip(expected) {
            assert!(
                (a - b).abs() <= 2e-3 * b.max(1.0),
                "{rgb:?} {out:?} {expected:?}"
            );
        }
    }
}
#[test]
fn ipt_domain_is_identity_without_compression_and_bounded_and_monotonic_on_gray() {
    let ipt = Ipt::new(1).unwrap();
    let c = Curve::new(ToneMap::Bt2390, 203.0, Target::sdr(203.0)).unwrap();
    assert!(c.is_identity());
    assert_eq!(c.map_ipt([10.0, -1.0, 250.0], &ipt), [10.0, 0.0, 203.0]);
    for black in [0.0, 0.05] {
        let target = Target {
            black_nits: black,
            ..Target::sdr(203.0)
        };
        let c = Curve::new(ToneMap::Bt2390, 1000.0, target).unwrap();
        assert!(!c.is_identity());
        let mut last = 0.0;
        for i in 0..=2000 {
            let out = c.map_ipt([i as f64 * 0.6; 3], &ipt);
            assert!(out.iter().all(|&v| (black..=203.0).contains(&v)), "{out:?}");
            assert!(out[1] + 1e-9 >= last, "{i} {out:?}");
            last = out[1];
        }
        assert!(
            c.map_ipt([0.0; 3], &ipt)
                .iter()
                .all(|v| (v - black).abs() < 1e-5)
        );
        assert_eq!(c.map_ipt([f64::NAN, 1.0, 1.0], &ipt), [black; 3]);
    }
    // The hull gain never raises chroma when intensity drops.
    for (from, to) in [(0.9, 0.6), (0.5, 0.49), (0.3, 0.1)] {
        let g = hull_gain(from, to);
        assert!(g > 0.0 && g <= 1.0, "{from} {to} {g}");
    }
    assert!((hull_gain(0.5, 0.5) - 1.0).abs() < 1e-15);
}
