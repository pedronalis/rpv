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
