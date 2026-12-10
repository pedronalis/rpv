use rpv_image::{Filter, filter::*};
fn filter(n: u32) -> Filter {
    match n {
        0 => Filter::Bilinear,
        1 => Filter::CatmullRom,
        _ => Filter::Lanczos3,
    }
}
#[test]
fn libplacebo_minimum_3632_coefficients_different_zero() {
    let mut equal = 0;
    let mut expected = std::collections::BTreeMap::new();
    let mut key = None;
    let mut table = None;
    for line in include_str!("fixtures/filter.csv").lines().skip(1) {
        let p: Vec<_> = line.split(',').collect();
        let v: Vec<f64> = p.iter().map(|s| s.parse().unwrap()).collect();
        let k = (v[0] as u32, v[1] as u32, v[2] as u32, v[3].to_bits());
        expected.insert((k, v[4] as usize, v[5] as u32), v[6]);
        if key != Some(k) {
            table = Some(weights(filter(k.0), k.1, k.2, v[3]).unwrap());
            key = Some(k);
        }
        let row = &table.as_ref().unwrap().rows[v[4] as usize];
        let actual = row
            .taps
            .iter()
            .find(|t| t.index == v[5] as u32)
            .map_or(0.0, |t| t.weight);
        assert!((actual - v[6]).abs() < 2e-12, "{line}: actual={actual}");
        equal += 1;
    }
    assert!(equal >= 3632);
    // Also reject extra coefficients absent from the oracle (implicit zeros).
    for &(f, n, m, offset) in expected
        .keys()
        .map(|(k, _, _)| k)
        .collect::<std::collections::BTreeSet<_>>()
    {
        let w = weights(filter(f), n, m, f64::from_bits(offset)).unwrap();
        for (row, r) in w.rows.iter().enumerate() {
            for t in &r.taps {
                let e = expected
                    .get(&((f, n, m, offset), row, t.index))
                    .copied()
                    .unwrap_or(0.0);
                assert!((t.weight - e).abs() < 2e-12);
            }
        }
    }
    eprintln!("filter: equal={equal}, different=0");
}
#[test]
fn dc_impulse_edges_and_alternating_reduction() {
    for f in [Filter::Bilinear, Filter::CatmullRom, Filter::Lanczos3] {
        for (n, m) in [(1, 1), (1, 17), (17, 1), (33, 65), (65, 33), (32768, 1)] {
            let w = weights(f, n, m, 0.0).unwrap();
            let dc = vec![0.37; n as usize];
            for (i, row) in w.rows.iter().enumerate() {
                assert!((row.taps.iter().map(|t| t.weight).sum::<f64>() - 1.0).abs() < 1e-12);
                assert!(row.taps.windows(2).all(|t| t[0].index < t[1].index));
                assert!(row.taps.iter().all(|t| t.index < n));
                assert!((w.sample(i, &dc, 0.0).unwrap() - 0.37).abs() < 1e-12);
            }
        }
        let alternating: Vec<_> = (0..128).map(|i| f64::from(i % 2)).collect();
        let w = weights(f, 128, 8, 0.0).unwrap();
        // Exclude clamp-extended boundaries: Lanczos3's widened radius is48.
        for row in 3..5 {
            assert!((w.sample(row, &alternating, 0.0).unwrap() - 0.5).abs() < 0.003);
        }
    }
    let w = weights(Filter::CatmullRom, 7, 28, 0.0).unwrap();
    let impulse = [0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0];
    assert!(
        w.rows
            .iter()
            .enumerate()
            .any(|(i, _)| w.sample(i, &impulse, 0.0).unwrap() < 0.0)
    );
    for i in 0..28 {
        assert!((0.0..=1.0).contains(&w.sample(i, &impulse, 1.0).unwrap()));
    }
}
#[test]
fn fractional_chroma_offsets_crop_and_invalid_bounds() {
    for f in [Filter::Bilinear, Filter::CatmullRom, Filter::Lanczos3] {
        // Axes of odd 4:2:0, 4:2:2, 4:4:4; offsets are explicit source units.
        for (n, m, offset) in [
            (33, 65, -0.25),
            (25, 49, -0.25),
            (49, 49, 0.0),
            (65, 65, 0.0),
            (65, 31, 1.5),
        ] {
            let w = weights(f, n, m, offset).unwrap();
            let ramp: Vec<_> = (0..n).map(f64::from).collect();
            for i in 0..m as usize {
                assert!(w.sample(i, &ramp, 1.0).unwrap().is_finite());
            }
        }
        for (n, m, o) in [
            (0, 1, 0.0),
            (1, 0, 0.0),
            (u32::MAX, 1, 0.0),
            (1, u32::MAX, 0.0),
            (1, 1, f64::NAN),
            (1, 1, 1e300),
        ] {
            assert!(weights(f, n, m, o).is_err());
        }
    }
    let w = weights(Filter::Bilinear, 1, 1, 0.0).unwrap();
    assert!(w.sample(0, &[f64::NAN], 0.0).is_err());
    assert!(w.sample(1, &[1.0], 0.0).is_err());
    assert!(w.sample(0, &[1.0], 1.1).is_err());
    assert!(w.sample(0, &[], 0.0).is_err());
}
#[test]
fn antiring_does_not_erase_reduced_odd_alternating_pattern() {
    for f in [Filter::Bilinear, Filter::CatmullRom, Filter::Lanczos3] {
        for (n, m) in [(17, 1), (129, 3)] {
            let w = weights(f, n, m, 0.0).unwrap();
            let pattern: Vec<_> = (0..n).map(|i| f64::from(i % 2)).collect();
            for i in 0..m as usize {
                let filtered = w.sample(i, &pattern, 0.0).unwrap();
                assert!(filtered > 0.25);
                assert_eq!(w.sample(i, &pattern, 1.0).unwrap(), filtered);
            }
        }
    }
}
#[test]
fn odd_chroma_uses_fixed_lattice_not_plane_dimension_ratio() {
    use rpv_image::ChromaLocation;
    let ramp: Vec<_> = (0..33).map(f64::from).collect();
    let left = chroma_weights(
        Filter::Bilinear,
        65,
        1,
        ChromaLocation::Left,
        Axis::Horizontal,
    )
    .unwrap();
    for (i, expected) in [(0, 0.0), (32, 16.0), (64, 32.0)] {
        assert!((left.sample(i, &ramp, 0.0).unwrap() - expected).abs() < 1e-12);
    }
    let center = chroma_weights(
        Filter::Bilinear,
        65,
        1,
        ChromaLocation::Center,
        Axis::Horizontal,
    )
    .unwrap();
    for (i, expected) in [(0, 0.0), (32, 15.75), (64, 31.75)] {
        assert!((center.sample(i, &ramp, 0.0).unwrap() - expected).abs() < 1e-12);
    }
    let mut impulse = vec![0.0; 33];
    impulse[16] = 1.0;
    for (i, expected) in [(30, 0.0), (31, 0.5), (32, 1.0), (33, 0.5), (34, 0.0)] {
        assert!((left.sample(i, &impulse, 0.0).unwrap() - expected).abs() < 1e-12);
    }
    assert_eq!(left.rows.len(), 65);
    let top = chroma_weights(
        Filter::Bilinear,
        49,
        1,
        ChromaLocation::TopLeft,
        Axis::Vertical,
    )
    .unwrap();
    let r: Vec<_> = (0..25).map(f64::from).collect();
    assert_eq!(top.sample(24, &r, 0.0).unwrap(), 12.0);
    let full = chroma_weights(
        Filter::Bilinear,
        65,
        0,
        ChromaLocation::Center,
        Axis::Horizontal,
    )
    .unwrap();
    let r: Vec<_> = (0..65).map(f64::from).collect();
    assert_eq!(full.sample(32, &r, 0.0).unwrap(), 32.0);
}
#[test]
fn polar_cubic_kernel_zeros_and_table() {
    assert_eq!(polar_cubic(0.0), 1.0);
    // Catmull-Rom: zero at 1 and at the radius, -1/16 at 1.5.
    assert_eq!(polar_cubic(1.0), 0.0);
    assert_eq!(polar_cubic(1.5), -0.0625);
    assert_eq!(polar_cubic(POLAR_RADIUS), 0.0);
    let polar = Polar::default();
    assert_eq!(polar.knots().len(), POLAR_INTERVALS + 1);
    assert_eq!(polar.weight(0.0), 1.0);
    assert_eq!(polar.weight(POLAR_RADIUS * POLAR_RADIUS), 0.0);
    for i in 1..200 {
        let r = i as f64 * POLAR_RADIUS / 200.0;
        // The r^3 term is not smooth in r^2 near 0: the first knot interval errs most.
        assert!((polar.weight(r * r) - polar_cubic(r)).abs() < 1e-4, "{r}");
    }
    assert!(Filter::PolarCubic.separable() == Filter::CatmullRom);
    assert!(weights(Filter::PolarCubic, 4, 8, 0.0).is_err());
}
#[test]
fn ewa_upscaled_impulse_is_round_and_flat_fields_stay_flat() {
    let polar = Polar::default();
    let mut dot = vec![0.0; 81];
    dot[40] = 1.0;
    let flat = vec![0.25; 81];
    let n = 9 * 8;
    let mut image = vec![0.0; n * n];
    for y in 0..n as u32 {
        for x in 0..n as u32 {
            let c = [polar_center(x, 9, n as u32), polar_center(y, 9, n as u32)];
            image[y as usize * n + x as usize] = polar.sample(&dot, [9, 9], c, 0.8).unwrap();
            let f = polar.sample(&flat, [9, 9], c, 0.8).unwrap();
            assert!((f - 0.25).abs() < 1e-12);
        }
    }
    // Transposition symmetry and equal response at equal radius along the
    // axis and the diagonal: a separable product kernel fails the latter.
    for y in 0..n {
        for x in 0..n {
            assert!((image[y * n + x] - image[x * n + y]).abs() < 1e-12);
        }
    }
    for r in [0.3, 0.6, 0.9, 1.2, 1.6] {
        let axis = polar.sample(&dot, [9, 9], [4.0 + r, 4.0], 0.0).unwrap();
        let d = r / 2f64.sqrt();
        let diagonal = polar.sample(&dot, [9, 9], [4.0 + d, 4.0 + d], 0.0).unwrap();
        // Normalization of the short cubic varies with the sub-sample phase (up
        // to ~5%); a separable product kernel differs by far more past r = 1
        // (its contours are squares).
        assert!(
            (axis - diagonal).abs() < 0.06 * axis.abs() + 1e-3,
            "{r} {axis} {diagonal}"
        );
    }
}
#[test]
fn polar_antiring_is_continuous_in_the_output_position() {
    // A tap entering or leaving a hard disc made the clamp range jump, which
    // drew straight seams in fine texture and wavy colour edges at large
    // upscales. Refining the sampling step must shrink every output step.
    let polar = Polar::default();
    let mut state = 0x2545_f491_4f6c_dd1du64;
    let texture: Vec<f64> = (0..256)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 11) as f64 / (1u64 << 53) as f64
        })
        .collect();
    let mut worst = 0f64;
    for row in 0..40 {
        let y = 5.0 + row as f64 * 0.137;
        let mut previous = polar.sample(&texture, [16, 16], [4.0, y], 1.0).unwrap();
        for step in 1..=80_000 {
            let x = 4.0 + step as f64 * 1e-4;
            let v = polar.sample(&texture, [16, 16], [x, y], 1.0).unwrap();
            worst = worst.max((v - previous).abs());
            previous = v;
        }
    }
    assert!(worst < 2e-3, "antiringing jumps by {worst}");
}
#[test]
fn ewa_antiring_clamps_to_the_nearest_four_samples() {
    let polar = Polar::default();
    let mut edge = vec![0.0; 64];
    for (i, v) in edge.iter_mut().enumerate() {
        *v = if i % 8 >= 4 { 1.0 } else { 0.0 };
    }
    let mut overshoot = 0f64;
    for x in 0..64 {
        let c = [polar_center(x, 8, 64), 3.5];
        let raw = polar.sample(&edge, [8, 8], c, 0.0).unwrap();
        let clamped = polar.sample(&edge, [8, 8], c, 1.0).unwrap();
        overshoot = overshoot.max(raw - 1.0).max(-raw);
        assert!((-1e-12..=1.0 + 1e-12).contains(&clamped));
    }
    assert!(
        overshoot > 0.01,
        "the polar kernel rings without antiringing"
    );
}
#[test]
fn polar_domains_round_trip_and_pin_their_endpoints() {
    use rpv_image::filter::Domain;
    let sigmoid = Domain::Sigmoid { white: 203.0 };
    assert!(sigmoid.forward(0.0).abs() < 1e-12);
    assert!((sigmoid.forward(203.0) - 1.0).abs() < 1e-12);
    assert_eq!(sigmoid.forward(-5.0), sigmoid.forward(0.0));
    assert_eq!(sigmoid.forward(400.0), sigmoid.forward(203.0));
    for v in [0.0, 0.01, 1.0, 20.0, 101.5, 180.0, 203.0] {
        assert!(
            (sigmoid.inverse(sigmoid.forward(v)) - v).abs() < 1e-9,
            "{v}"
        );
    }
    // Dark tones get room, as in gamma light: 2% of white sits near 0.18.
    assert!((0.15..0.2).contains(&sigmoid.forward(4.06)));
    for v in [-300.0, -0.5, 0.0, 0.5, 100.0, 1000.0, 9999.0] {
        let y = Domain::Pq.forward(v);
        assert!(y.abs() <= 1.0 && (y >= 0.0) == (v >= 0.0));
        assert!(
            (Domain::Pq.inverse(y) - v).abs() < 1e-6 * v.abs().max(1.0),
            "{v}"
        );
    }
    assert_eq!(Domain::Linear.forward(-3.0), -3.0);
}

#[test]
fn ewa_lanczossharp_kernel_zeros_table_and_bessel_anchors() {
    // J1 anchors: J1(0)=0, J1(1)=0.44005058574493355, first zero 3.8317059702075125.
    assert!(bessel_j1(0.0).abs() < 1e-15);
    assert!((bessel_j1(1.0) - 0.440_050_585_744_933_55).abs() < 1e-14);
    assert!(bessel_j1(3.831_705_970_207_512_5).abs() < 1e-13);
    assert_eq!(jinc(0.0), 1.0);
    assert!(jinc(JINC_FIRST_ZERO).abs() < 1e-13);
    assert!(jinc(EWA_LANCZOS_RADIUS).abs() < 1e-13);
    assert_eq!(ewa_lanczossharp(0.0), 1.0);
    assert_eq!(ewa_lanczossharp(EWA_LANCZOS_RADIUS), 0.0);
    // The kernel (blur applied to its own argument) crosses zero at blur * first zero.
    assert!(ewa_lanczossharp(EWA_LANCZOS_BLUR * JINC_FIRST_ZERO).abs() < 1e-12);
    let ewa = EwaLanczosSharp::default();
    assert_eq!(ewa.knots().len(), EWA_INTERVALS + 1);
    assert_eq!(ewa.weight(0.0), 1.0);
    assert_eq!(ewa.weight(EWA_LANCZOS_RADIUS * EWA_LANCZOS_RADIUS), 0.0);
    for i in 1..300 {
        let r = i as f64 * EWA_LANCZOS_RADIUS / 300.0;
        assert!(
            (ewa.weight(r * r) - ewa_lanczossharp(r)).abs() < 2e-4,
            "{r}"
        );
    }
    // The catalogue's polar table is untouched by the new kernel.
    assert_eq!(Polar::default().knots().len(), POLAR_INTERVALS + 1);
    assert_eq!(Polar::default().weight(0.0), 1.0);
}
#[test]
fn ewa_lanczossharp_weights_sum_to_one_and_flat_fields_stay_flat() {
    let ewa = EwaLanczosSharp::default();
    // The 8x8 window holds every tap inside the radius at any sub-sample phase.
    for fy in 0..10 {
        for fx in 0..10 {
            let frac = [fx as f64 / 10.0, fy as f64 / 10.0];
            let mut sum = 0.0;
            let mut outside = 0.0;
            for j in -6..=7 {
                for i in -6..=7 {
                    let (dx, dy) = (f64::from(i) - frac[0], f64::from(j) - frac[1]);
                    let w = ewa.weight(dx * dx + dy * dy);
                    sum += w;
                    if !(-3..=4).contains(&i) || !(-3..=4).contains(&j) {
                        outside += w.abs();
                    }
                }
            }
            assert_eq!(outside, 0.0, "{frac:?}");
            assert!(sum > 1.0, "{frac:?} {sum}");
            let mut field = vec![0.37; 100];
            let v = ewa.sample(&field, [10, 10], [4.0 + frac[0], 4.0 + frac[1]], 0.6);
            assert!((v.unwrap() - 0.37).abs() < 1e-12);
            // Normalized weights (what `sample` applies) sum to one: a ramp's mean is kept.
            field
                .iter_mut()
                .enumerate()
                .for_each(|(i, p)| *p = (i % 10) as f64);
            let r = ewa
                .sample(&field, [10, 10], [4.0 + frac[0], 4.0 + frac[1]], 0.0)
                .unwrap();
            assert!((r - (4.0 + frac[0])).abs() < 0.02, "{frac:?} {r}");
        }
    }
}
#[test]
fn ewa_lanczossharp_step_edge_overshoot_is_bounded_by_antiring() {
    let ewa = EwaLanczosSharp::default();
    let n = 16usize;
    let step: Vec<f64> = (0..n * n)
        .map(|i| if i % n < 8 { 0.0 } else { 1.0 })
        .collect();
    let (mut raw, mut ring, mut mixed) = (0.0f64, 0.0f64, 0.0f64);
    for k in 0..160 {
        let c = [4.0 + k as f64 * 0.05, 8.3];
        let over = |a: f64| {
            let v = ewa.sample(&step, [16, 16], c, a).unwrap();
            (-v).max(v - 1.0).max(0.0)
        };
        raw = raw.max(over(0.0));
        ring = ring.max(over(1.0));
        mixed = mixed.max(over(0.6));
    }
    assert!(raw > 0.01, "the unclamped kernel rings: {raw}");
    // Full antiring keeps the step inside the data range plus a small fade margin.
    assert!(ring <= 0.25 * raw + 1e-9, "{ring} {raw}");
    // The mix is the linear blend of the two results, so the overshoot never exceeds
    // (1 - antiring) of the raw one plus antiring of the clamped one.
    assert!(mixed <= 0.4 * raw + 0.6 * ring + 1e-9, "{mixed}");
    assert!(mixed < raw);
}
