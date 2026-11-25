use super::*;

/// A deterministic pseudo-random byte stream, so the pictures are the same on every run.
fn noise(seed: &mut u64) -> f64 {
    *seed = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    ((*seed >> 33) % 1000) as f64 / 1000.0 - 0.5
}

const W: usize = 1920;
const H: usize = 1080;

/// Flat colour areas with inked outlines: dark vertical and horizontal lines two samples wide
/// (at full size) on bright flat areas.
fn drawn() -> Vec<f64> {
    let mut v = vec![180.0; W * H];
    for y in 0..H {
        for x in 0..W {
            let area = if (x / 480 + y / 270) % 2 == 0 {
                180.0
            } else {
                120.0
            };
            let line = x % 96 < 4 || y % 108 < 4;
            v[y * W + x] = if line { 40.0 } else { area };
        }
    }
    v
}

/// Smooth shading with heavy grain: no flat area, no lines.
fn photographed(amount: f64) -> Vec<f64> {
    let mut seed = 7;
    (0..W * H)
        .map(|i| {
            let (x, y) = ((i % W) as f64, (i / W) as f64);
            100.0 + 40.0 * (x / 300.0).sin() * (y / 200.0).cos() + amount * noise(&mut seed)
        })
        .collect()
}

#[test]
fn a_drawn_frame_has_lines_and_no_texture() {
    let f = measure(&drawn(), W, H, 1.0).unwrap();
    assert!(f.line > 10.0 * FRAME_LINE_MIN, "{f:?}");
    assert!(f.mid < 0.05, "{f:?}");
    assert!(looks_drawn(&f));
}

#[test]
fn a_grainy_photograph_has_no_lines_and_a_lot_of_texture() {
    let f = measure(&photographed(40.0), W, H, 1.0).unwrap();
    assert!(f.line < FRAME_LINE_MIN, "{f:?}");
    assert!(!looks_drawn(&f));
}

#[test]
fn grain_on_a_drawn_frame_does_not_hide_it() {
    // Cel-era sources carry film grain over the drawing.
    let mut seed = 3;
    let grainy: Vec<f64> = drawn().iter().map(|v| v + 6.0 * noise(&mut seed)).collect();
    let f = measure(&grainy, W, H, 1.0).unwrap();
    assert!(looks_drawn(&f), "{f:?}");
}

#[test]
fn ten_bit_samples_are_scaled_and_other_sizes_work() {
    let eight = measure(&drawn(), W, H, 1.0).unwrap();
    let ten: Vec<f64> = drawn().iter().map(|v| v * 4.0).collect();
    let f = measure(&ten, W, H, 4.0).unwrap();
    assert!((f.line - eight.line).abs() < 1e-9 && (f.mid - eight.mid).abs() < 1e-9);
    // 720p and an odd width do not read out of bounds.
    let small: Vec<f64> = (0..1279 * 720)
        .map(|i| if i % 1279 % 40 < 3 { 40.0 } else { 180.0 })
        .collect();
    assert!(measure(&small, 1279, 720, 1.0).is_some());
}

#[test]
fn a_dark_or_tiny_frame_says_nothing() {
    assert_eq!(measure(&vec![16.0; W * H], W, H, 1.0), None);
    assert_eq!(measure(&vec![100.0; 32 * 32], 32, 32, 1.0), None);
    assert_eq!(measure(&[100.0; 10], W, H, 1.0), None);
    // Half the frame black (letterbox) does not stop the lit half from being judged.
    let mut v = drawn();
    v[..W * H / 4].fill(0.0);
    v[W * H * 3 / 4..].fill(0.0);
    assert!(looks_drawn(&measure(&v, W, H, 1.0).unwrap()));
}

fn frame(line: f64, mid: f64) -> Frame {
    Frame { line, mid }
}

#[test]
fn the_verdict_goes_to_anime_film_or_unknown_and_doubt_is_unknown() {
    let drawn = frame(1e-3, 0.2);
    let lines_but_textured = frame(1e-3, 0.5);
    let plain = frame(2e-5, 0.6);
    // Two thirds of the frames look drawn: anime. One less: unknown.
    assert_eq!(classify(&[drawn; 6]), Content::Anime);
    let four: Vec<Frame> = [drawn; 4].into_iter().chain([plain; 2]).collect();
    assert_eq!(classify(&four), Content::Anime);
    let three: Vec<Frame> = [drawn; 3].into_iter().chain([plain; 3]).collect();
    assert_eq!(classify(&three), Content::Unknown);
    assert_eq!(classify(&[drawn, drawn, drawn]), Content::Anime);
    assert_eq!(classify(&[drawn, drawn]), Content::Unknown);
    assert_eq!(classify(&[drawn, plain]), Content::Unknown);
    // Film: no drawn frame, little line art, much texture.
    assert_eq!(classify(&[plain; 6]), Content::Film);
    assert_eq!(classify(&[plain; 2]), Content::Film);
    // Lines with texture, or texture with a drawn-looking frame, stay unknown.
    assert_eq!(classify(&[lines_but_textured; 6]), Content::Unknown);
    assert_eq!(
        classify(&[frame(1e-3, 0.2), plain, plain]),
        Content::Unknown
    );
    assert_eq!(classify(&[frame(2e-5, 0.3); 6]), Content::Unknown);
    // Too few measurable frames, or none.
    assert_eq!(classify(&[drawn]), Content::Unknown);
    assert_eq!(classify(&[]), Content::Unknown);
}

#[test]
fn thresholds_keep_their_calibrated_margins() {
    // A frame just under either bound is not drawn.
    assert!(!looks_drawn(&frame(FRAME_LINE_MIN * 0.99, 0.1)));
    assert!(!looks_drawn(&frame(1e-3, FRAME_MID_MAX * 1.01)));
    assert!(looks_drawn(&frame(FRAME_LINE_MIN, FRAME_MID_MAX)));
}
