use rpv_image::noise::*;
#[test]
fn spatial_noise_is_nonzero_bounded_and_frame_stable() {
    let n = dither(17, 31, 123, 8);
    assert_ne!(n, 0.0);
    assert!(n.abs() < 0.5 / 255.0);
    assert_eq!(n, dither(17, 31, 123, 8));
    assert_ne!(n, dither(17, 31, 124, 8));
}
#[test]
fn independent_minimum_1817_noise_and_deband_vectors_different_zero() {
    let mut equal = 0;
    for line in include_str!("fixtures/dither.csv").lines().skip(1) {
        let p: Vec<_> = line.split(',').collect();
        let x = p[0].parse().unwrap();
        let y = p[1].parse().unwrap();
        let frame = p[2].parse().unwrap();
        let depth = p[3].parse().unwrap();
        let expected: f64 = p[4].parse().unwrap();
        assert_eq!(
            dither(x, y, frame, depth).to_bits(),
            expected.to_bits(),
            "{line}"
        );
        equal += 1;
    }
    let mut cases =
        std::collections::BTreeMap::<u32, (u32, u32, Vec<[f64; 3]>, Vec<[f64; 3]>)>::new();
    for line in include_str!("fixtures/deband.csv").lines().skip(1) {
        let p: Vec<_> = line.split(',').collect();
        let case = p[0].parse().unwrap();
        let width = p[1].parse().unwrap();
        let height = p[2].parse().unwrap();
        let index: usize = p[3].parse().unwrap();
        let values: Vec<f64> = p[4..].iter().map(|s| s.parse().unwrap()).collect();
        let entry = cases.entry(case).or_insert((width, height, vec![], vec![]));
        assert_eq!(entry.2.len(), index);
        entry.2.push([values[0], values[1], values[2]]);
        entry.3.push([values[3], values[4], values[5]]);
    }
    for (case, (w, h, input, expected)) in cases {
        let result = deband(
            &input,
            w,
            h,
            Deband {
                enabled: true,
                ..Deband::default()
            },
        )
        .unwrap();
        for (a, b) in result.iter().zip(&expected) {
            for i in 0..3 {
                assert!((a[i] - b[i]).abs() <= 1e-15);
            }
            equal += 1;
        }
        if case == 0 {
            assert_ne!(result, input);
            let deltas: Vec<_> = result
                .iter()
                .zip(&input)
                .map(|(a, b)| a[0] - b[0])
                .collect();
            let max = deltas.iter().map(|v| v.abs()).fold(0.0, f64::max);
            let mean = deltas.iter().sum::<f64>() / deltas.len() as f64;
            let changed = deltas.iter().filter(|&&v| v.abs() > 1e-15).count();
            assert!(max <= 0.11 / 255.0 && mean.abs() < 1e-15);
            eprintln!(
                "deband ramp: changed={changed}/{}, max_delta_LSB={:.9}, mean_delta_LSB={:.9}",
                deltas.len(),
                max * 255.0,
                mean * 255.0
            );
        }
        if case == 1 || case == 2 {
            assert!(
                result.iter().zip(&input).all(|(a, b)| a == b),
                "edge/texture case{case} changed"
            );
            eprintln!(
                "deband case{case}: edge/texture pixels={} unchanged",
                input.len()
            );
        }
        assert_eq!(deband(&input, w, h, Deband::default()).unwrap(), input);
    }
    assert!(equal >= 1817);
    eprintln!("noise: equal={equal}, different=0");
}
#[test]
fn noise_bias_distribution_and_quantization_are_measured() {
    let mut sum = 0.0;
    let mut sum2 = 0.0;
    let mut bins = [0u32; 16];
    let mut min = 1.0_f64;
    let mut max = -1.0_f64;
    for y in 0..1024 {
        for x in 0..1024 {
            let n = dither(x, y, 0x0123456789abcdef, 10) * 1023.0;
            assert!(n.abs() < 0.5);
            sum += n;
            sum2 += n * n;
            bins[((n + 0.5) * 16.0) as usize] += 1;
            min = min.min(n);
            max = max.max(n);
        }
    }
    let count = 1048576.0;
    let mean = sum / count;
    let variance = sum2 / count - mean * mean;
    assert!(mean.abs() < 0.001);
    assert!((variance - 1.0 / 12.0).abs() < 0.001);
    assert!(min < -0.49 && max > 0.49);
    for n in bins {
        assert!((n as f64 / count - 1.0 / 16.0).abs() < 0.00125);
    }
    eprintln!(
        "dither stats: samples=1048576, mean_LSB={mean:.9}, variance_LSB2={variance:.9}, range=[{min:.9},{max:.9}], bins={bins:?}"
    );
    for depth in [8, 10] {
        let levels = ((1u32 << depth) - 1) as f64;
        for value in [0.1, 0.2, 0.499, 0.7, 0.9] {
            let mut error = 0.0;
            for y in 0..256 {
                for x in 0..256 {
                    let q = quantize(value, x, y, 123, depth).unwrap();
                    error += f64::from(q) - value * levels;
                }
            }
            let mean = error / 65536.0;
            assert!(
                mean.abs() < 0.01,
                "depth={depth} value={value} error={mean}"
            );
            eprintln!("quantize: depth={depth} value={value}, mean_error_LSB={mean:.8}");
        }
    }
}
#[test]
fn deband_default_texture_edges_and_parameter_guards() {
    let constant = vec![[0.4, 0.3, 0.2]; 35];
    let params = Deband {
        enabled: true,
        ..Deband::default()
    };
    assert_eq!(deband(&constant, 7, 5, params).unwrap(), constant);
    let single = [[0.2, 0.3, 0.4]];
    assert_eq!(deband(&single, 1, 1, params).unwrap(), single);
    for depth in [0, 7, 17, 255] {
        assert_eq!(dither(u32::MAX, u32::MAX, u64::MAX, depth), 0.0);
        assert!(quantize(0.5, 0, 0, 0, depth).is_err());
    }
    for depth in [8, 10, 16] {
        assert_eq!(quantize(-1.0, 0, 0, 0, depth).unwrap(), 0);
        assert_eq!(
            quantize(2.0, 0, 0, 0, depth).unwrap(),
            ((1u32 << depth) - 1) as u16
        );
        assert!(quantize(f64::NAN, 0, 0, 0, depth).is_err());
    }
    for p in [
        Deband {
            radius: 0,
            ..params
        },
        Deband {
            radius: 17,
            ..params
        },
        Deband {
            threshold: f64::NAN,
            ..params
        },
        Deband {
            threshold: 0.1,
            ..params
        },
        Deband {
            strength: -1.0,
            ..params
        },
        Deband {
            strength: f64::INFINITY,
            ..params
        },
    ] {
        assert!(deband(&single, 1, 1, p).is_err());
    }
    for (w, h) in [(0, 1), (1, 0), (u32::MAX, 1), (4097, 4097), (1, 2)] {
        assert!(deband(&single, w, h, params).is_err());
    }
    assert!(deband(&[[f64::NAN, 0.0, 0.0]], 1, 1, Deband::default()).is_err());
    assert!(deband(&[[1.1, 0.0, 0.0]], 1, 1, params).is_err());
    // Larger radii and threshold/strength zero remain defined at boundaries.
    for p in [
        Deband {
            radius: 16,
            ..params
        },
        Deband {
            threshold: 0.0,
            ..params
        },
        Deband {
            strength: 0.0,
            ..params
        },
    ] {
        assert_eq!(deband(&single, 1, 1, p).unwrap(), single);
    }
}
