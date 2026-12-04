use rpv_image::restore::dering_chroma;

/// Luma with a dark stroke boundary at x = 64 (luma), chroma step at chroma x = 32.
fn stroke_luma(w: u32, h: u32, scale: f64) -> Vec<f64> {
    (0..w * h)
        .map(|i| {
            if i % w < 64 {
                40.0 * scale
            } else {
                200.0 * scale
            }
        })
        .collect()
}

fn ringing_chroma(cw: u32, ch: u32, scale: f64) -> (Vec<f64>, Vec<f64>) {
    let clean: Vec<f64> = (0..cw * ch)
        .map(|i| if i % cw < 32 { 90.0 } else { 170.0 })
        .collect();
    // Codec ringing on both sides of the chroma edge, decaying with distance.
    let ring = |x: u32| match x {
        29 => 4.0,
        30 => -8.0,
        33 => 9.0,
        34 => -4.0,
        _ => 0.0,
    };
    let noisy = (0..cw * ch)
        .map(|i| (clean[i as usize] + ring(i % cw)) * scale)
        .collect();
    (clean.iter().map(|v| v * scale).collect(), noisy)
}

#[test]
fn ringing_next_to_a_luma_stroke_is_reduced_and_nothing_else_moves() {
    for (depth, scale) in [(8_u8, 1.0), (10, 4.0)] {
        let (w, h) = (128, 32);
        let (cw, ch) = (64, 16);
        let luma = stroke_luma(w, h, scale);
        let (clean, noisy) = ringing_chroma(cw, ch, scale);
        let out = dering_chroma(&noisy, &luma, w, h, depth, false).unwrap();
        let error = |p: &[f64]| -> f64 {
            (0..ch)
                .flat_map(|y| [30, 33].map(|x| (y * cw + x) as usize))
                .map(|i| (p[i] - clean[i]).abs())
                .sum()
        };
        assert!(
            error(&out) < 0.5 * error(&noisy),
            "depth {depth}: {} -> {}",
            error(&noisy),
            error(&out)
        );
        for y in 0..ch {
            for x in 0..cw {
                let i = (y * cw + x) as usize;
                // Chroma 31 and 32 cover the luma edge; 30 and 33 form the band.
                if x != 30 && x != 33 {
                    assert_eq!(out[i], noisy[i], "depth {depth} at {x},{y}");
                }
            }
        }
        let grain = dering_chroma(&noisy, &luma, w, h, depth, true).unwrap();
        assert!(error(&grain) < error(&noisy) && error(&grain) >= error(&out));
    }
}

#[test]
fn flat_chroma_is_bit_exact_even_under_strong_luma_edges() {
    let (w, h) = (96, 64);
    // Eight-pixel luma checkerboard: edges everywhere.
    let luma: Vec<f64> = (0..w * h)
        .map(|i| {
            if ((i % w) / 8 + (i / w) / 8) % 2 == 0 {
                30.0
            } else {
                220.0
            }
        })
        .collect();
    let flat = vec![128.0; 48 * 32];
    assert_eq!(flat, dering_chroma(&flat, &luma, w, h, 8, false).unwrap());
    let flat10 = vec![512.0; 48 * 32];
    let luma10: Vec<f64> = luma.iter().map(|v| v * 4.0).collect();
    assert_eq!(
        flat10,
        dering_chroma(&flat10, &luma10, w, h, 10, false).unwrap()
    );
}

#[test]
fn chroma_without_luma_edges_is_bit_exact() {
    let (w, h) = (128, 32);
    let luma = vec![120.0; (w * h) as usize];
    let (_, noisy) = ringing_chroma(64, 16, 1.0);
    assert_eq!(noisy, dering_chroma(&noisy, &luma, w, h, 8, false).unwrap());
}

#[test]
fn odd_extent_and_invalid_input() {
    // 5x3 luma -> 3x2 chroma.
    let luma = vec![10.0; 15];
    assert_eq!(
        vec![7.0; 6],
        dering_chroma(&[7.0; 6], &luma, 5, 3, 8, false).unwrap()
    );
    assert!(dering_chroma(&[7.0; 5], &luma, 5, 3, 8, false).is_err());
    assert!(dering_chroma(&[7.0; 6], &luma[..14], 5, 3, 8, false).is_err());
    assert!(dering_chroma(&[300.0; 6], &luma, 5, 3, 8, false).is_err());
    assert!(dering_chroma(&[7.0; 6], &luma, 5, 3, 9, false).is_err());
}
