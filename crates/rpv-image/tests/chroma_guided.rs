use rpv_image::{ChromaLocation, filter::Polar, restore::chroma_guided};

const LOCATIONS: [ChromaLocation; 6] = [
    ChromaLocation::Left,
    ChromaLocation::Center,
    ChromaLocation::TopLeft,
    ChromaLocation::Top,
    ChromaLocation::BottomLeft,
    ChromaLocation::Bottom,
];

#[test]
fn random_samples_stay_in_the_local_support_range() {
    let extent = [33u32, 25u32];
    let cw = extent[0].div_ceil(2);
    let ch = extent[1].div_ceil(2);
    let mut state = 0x12345678u32;
    for depth in [8, 10] {
        let max = f64::from((1u32 << depth) - 1);
        let mut random = || {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            f64::from(state >> 8) / 16777215.0 * max
        };
        let chroma: Vec<_> = (0..cw * ch).map(|_| random()).collect();
        let guide: Vec<_> = (0..extent[0] * extent[1]).map(|_| random()).collect();
        for location in LOCATIONS {
            let result = chroma_guided(&chroma, &guide, extent, location, depth).unwrap();
            let offset = location.offset([1, 1]).unwrap();
            for y in 0..extent[1] {
                for x in 0..extent[0] {
                    let center = [
                        (f64::from(x) - offset[0]) * 0.5,
                        (f64::from(y) - offset[1]) * 0.5,
                    ];
                    let base = center.map(|v| v.floor() as i32);
                    let (mut low, mut high) = (max, 0.0f64);
                    for dy in -1..=2 {
                        for dx in -1..=2 {
                            if (f64::from(base[0] + dx) - center[0]).powi(2)
                                + (f64::from(base[1] + dy) - center[1]).powi(2)
                                >= 4.0
                            {
                                continue;
                            }
                            let sx = (base[0] + dx).clamp(0, cw as i32 - 1) as u32;
                            let sy = (base[1] + dy).clamp(0, ch as i32 - 1) as u32;
                            let v = chroma[(sy * cw + sx) as usize];
                            low = low.min(v);
                            high = high.max(v);
                        }
                    }
                    let v = result[(y * extent[0] + x) as usize];
                    assert!(
                        v >= low - 1e-10 && v <= high + 1e-10,
                        "{depth} {location:?} ({x},{y}): {v} outside {low}..{high}"
                    );
                }
            }
        }
    }
}

#[test]
fn aligned_luma_edge_shortens_the_chroma_transition() {
    let extent = [64, 8];
    let chroma: Vec<_> = (0..32 * 4)
        .map(|i| if i % 32 < 16 { 256.0 } else { 768.0 })
        .collect();
    let guide: Vec<_> = (0..64 * 8)
        .map(|i| if i % 64 < 32 { 160.0 } else { 880.0 })
        .collect();
    let polar = Polar::default();
    for location in LOCATIONS {
        let offset = location.offset([1, 1]).unwrap();
        let result = chroma_guided(&chroma, &guide, extent, location, 10).unwrap();
        // Integrated transition width in pixels: a fractional edge counts too.
        let mut widths = [0.0; 2];
        for x in 24..40 {
            let base = polar
                .sample(
                    &chroma,
                    [32, 4],
                    [(f64::from(x) - offset[0]) * 0.5, (3.0 - offset[1]) * 0.5],
                    1.0,
                )
                .unwrap();
            for (i, v) in [base, result[3 * 64 + x as usize]].into_iter().enumerate() {
                let t = ((v - 256.0) / 512.0).clamp(0.0, 1.0);
                widths[i] += 4.0 * t * (1.0 - t);
            }
        }
        println!("{location:?}: polar={} guided={}", widths[0], widths[1]);
        assert!(widths[1] < widths[0] * 0.5, "{location:?}: {widths:?}");
    }
}

#[test]
fn smooth_area_agrees_with_polar_within_one_ten_bit_code() {
    let extent = [32, 24];
    let polar = Polar::default();
    for depth in [8, 10] {
        let scale = f64::from(1u32 << (depth - 8));
        let guide = vec![128.0 * scale; 32 * 24];
        for slope in [0.0, 0.125] {
            let chroma: Vec<_> = (0..16 * 12)
                .map(|i| scale * (120.0 + slope * f64::from(i % 16 + i / 16)))
                .collect();
            for location in LOCATIONS {
                let offset = location.offset([1, 1]).unwrap();
                let result = chroma_guided(&chroma, &guide, extent, location, depth).unwrap();
                for y in 0..24 {
                    for x in 0..32 {
                        let base = polar
                            .sample(
                                &chroma,
                                [16, 12],
                                [
                                    (f64::from(x) - offset[0]) * 0.5,
                                    (f64::from(y) - offset[1]) * 0.5,
                                ],
                                1.0,
                            )
                            .unwrap();
                        let error = (base - result[(y * 32 + x) as usize]).abs() * 1023.0
                            / f64::from((1u32 << depth) - 1);
                        assert!(error < 1.0, "{location:?}: {error} codes");
                        if slope == 0.0 {
                            assert_eq!(result[(y * 32 + x) as usize], 120.0 * scale);
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn flat_guide_preserves_polar_even_on_chroma_only_edges() {
    let extent = [9, 7];
    let guide = vec![128.0; 63];
    let chroma: Vec<_> = (0..20).map(|i| f64::from((i * 73 + 19) % 256)).collect();
    let polar = Polar::default();
    for location in LOCATIONS {
        let offset = location.offset([1, 1]).unwrap();
        let result = chroma_guided(&chroma, &guide, extent, location, 8).unwrap();
        let mut max_error = 0.0f64;
        for y in 0..7 {
            for x in 0..9 {
                let expected = polar
                    .sample(
                        &chroma,
                        [5, 4],
                        [
                            (f64::from(x) - offset[0]) * 0.5,
                            (f64::from(y) - offset[1]) * 0.5,
                        ],
                        1.0,
                    )
                    .unwrap();
                max_error = max_error.max((result[(y * 9 + x) as usize] - expected).abs());
            }
        }
        println!("flat {location:?}: max error={max_error}");
        assert!(max_error < 1e-10);
    }
}
