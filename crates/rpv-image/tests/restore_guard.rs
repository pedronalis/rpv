use rpv_image::restore::{denoise, guard};

const W: u32 = 96;
const H: u32 = 64;

fn noise(seed: &mut u32) -> f64 {
    *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
    f64::from(*seed >> 8) / 16777215.0 - 0.5
}
/// Flat field with uniform noise of the given sigma (eight-bit codes), rounded to codes.
fn flat(level: f64, sigma: f64, depth: u8) -> Vec<f64> {
    let mut seed = 11;
    let scale = f64::from(1_u32 << (depth - 8));
    (0..W * H)
        .map(|_| ((level + sigma * 12_f64.sqrt() * noise(&mut seed)) * scale).round())
        .collect()
}
fn at(x: u32, y: u32) -> usize {
    (y * W + x) as usize
}
/// 5x5 box high-pass with clamped coordinates, the "fine texture" of a plane.
fn high_pass(plane: &[f64]) -> Vec<f64> {
    let mut out = vec![0.0; plane.len()];
    for y in 0..H as i32 {
        for x in 0..W as i32 {
            let mut sum = 0.0;
            for dy in -2..=2 {
                for dx in -2..=2 {
                    sum += plane[at(
                        (x + dx).clamp(0, W as i32 - 1) as u32,
                        (y + dy).clamp(0, H as i32 - 1) as u32,
                    )];
                }
            }
            out[at(x as u32, y as u32)] = plane[at(x as u32, y as u32)] - sum / 25.0;
        }
    }
    out
}
/// Share of the source's fine texture present in `plane`: regression slope of its high-pass
/// on the source's.
fn kept(plane: &[f64], source: &[f64]) -> f64 {
    let (a, b) = (high_pass(plane), high_pass(source));
    a.iter().zip(&b).map(|(a, b)| a * b).sum::<f64>() / b.iter().map(|b| b * b).sum::<f64>()
}

#[test]
fn a_zero_floor_returns_the_proposal_bit_for_bit() {
    for depth in [8, 10] {
        let source = flat(120.0, 2.0, depth);
        let proposed: Vec<f64> = source.iter().map(|v| v + 0.37).collect();
        let out = guard(&source, &proposed, W, H, depth, &[0.0; 8]).unwrap();
        assert!(
            out.iter()
                .zip(&proposed)
                .all(|(a, b)| a.to_bits() == b.to_bits())
        );
    }
}
#[test]
fn an_unchanged_picture_stays_unchanged() {
    for depth in [8, 10] {
        let source = flat(120.0, 2.0, depth);
        let out = guard(&source, &source, W, H, depth, &[1.5; 8]).unwrap();
        assert!(
            out.iter()
                .zip(&source)
                .all(|(a, b)| a.to_bits() == b.to_bits())
        );
    }
}
#[test]
fn flat_texture_at_the_floor_survives_a_smoothing_proposal() {
    for depth in [8, 10] {
        let source = flat(120.0, 1.5, depth);
        let proposed = denoise(&source, W, H, depth).unwrap();
        let unguarded = kept(&proposed, &source);
        let out = guard(&source, &proposed, W, H, depth, &[1.5; 8]).unwrap();
        let guarded = kept(&out, &source);
        assert!(unguarded < 0.7, "the proposal must smooth: {unguarded}");
        assert!(
            guarded >= 0.9,
            "depth {depth}: kept {guarded} (unguarded {unguarded})"
        );
    }
}
#[test]
fn beside_a_strong_step_with_ripple_the_proposal_passes_in_full() {
    for depth in [8, 10] {
        let scale = f64::from(1_u32 << (depth - 8));
        // A step at x = 48 with ringing on both sides; the proposal removes the ringing.
        let ideal = |x: u32| if x < 48 { 60.0 } else { 180.0 };
        let ring = |x: u32| {
            let d = f64::from(x) - 47.5;
            if d.abs() > 6.0 {
                0.0
            } else {
                8.0 * (-d.abs() / 3.0).exp()
                    * if x.is_multiple_of(2) == (x < 48) {
                        1.0
                    } else {
                        -1.0
                    }
            }
        };
        let source: Vec<f64> = (0..W * H)
            .map(|i| ((ideal(i % W) + ring(i % W)) * scale).round())
            .collect();
        let proposed: Vec<f64> = (0..W * H).map(|i| ideal(i % W) * scale).collect();
        let out = guard(&source, &proposed, W, H, depth, &[0.15; 8]).unwrap();
        let largest = source
            .iter()
            .zip(&proposed)
            .map(|(s, p)| (p - s).abs())
            .fold(0.0, f64::max);
        let worst = out
            .iter()
            .zip(&proposed)
            .map(|(o, p)| (o - p).abs())
            .fold(0.0, f64::max);
        assert!(largest > 6.0 * scale);
        assert!(
            worst <= 0.02 * largest,
            "depth {depth}: {worst} of {largest}"
        );
    }
}
#[test]
fn invalid_input_is_rejected() {
    let ok = flat(100.0, 1.0, 8);
    let floor = [1.0; 8];
    assert!(guard(&ok, &ok, 0, H, 8, &floor).is_err());
    assert!(guard(&ok, &ok[1..], W, H, 8, &floor).is_err());
    assert!(guard(&ok, &ok, W, H, 12, &floor).is_err());
    assert!(guard(&ok, &ok, W, H, 8, &[f64::NAN; 8]).is_err());
    assert!(guard(&ok, &ok, W, H, 8, &[-1.0; 8]).is_err());
    let mut bad = ok.clone();
    bad[3] = 300.0;
    assert!(guard(&bad, &ok, W, H, 8, &floor).is_err());
    let mut bad = ok.clone();
    bad[3] = f64::INFINITY;
    assert!(guard(&ok, &bad, W, H, 8, &floor).is_err());
}
