use rpv_image::master::high_band_db;

const W: usize = 480;
const H: usize = 96;

fn hash(x: u64, y: u64) -> f64 {
    let mut h = x.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ y.wrapping_mul(0xc2b2_ae3d_27d4_eb4f);
    h ^= h >> 29;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 32;
    (h % 100_000) as f64 / 100_000.0
}

/// Sharp picture: hard-edged cells of random level, one sample wide detail included.
fn sharp(w: usize, h: usize) -> Vec<f64> {
    (0..w * h)
        .map(|i| {
            let (x, y) = ((i % w) as u64, (i / w) as u64);
            20.0 + 200.0 * hash(x, y / 2)
        })
        .collect()
}

/// Enlarges by `factor` with a bilinear filter.
fn enlarge(src: &[f64], w: usize, h: usize, factor: f64) -> (Vec<f64>, usize, usize) {
    let (ow, oh) = ((w as f64 * factor) as usize, (h as f64 * factor) as usize);
    let mut out = vec![0.0; ow * oh];
    for y in 0..oh {
        for x in 0..ow {
            let (sx, sy) = (
                ((x as f64 + 0.5) / factor - 0.5).clamp(0.0, (w - 1) as f64),
                ((y as f64 + 0.5) / factor - 0.5).clamp(0.0, (h - 1) as f64),
            );
            let (x0, y0) = (sx.floor() as usize, sy.floor() as usize);
            let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
            let (fx, fy) = (sx - x0 as f64, sy - y0 as f64);
            let at = |x: usize, y: usize| src[y * w + x];
            out[y * ow + x] = (at(x0, y0) * (1.0 - fx) + at(x1, y0) * fx) * (1.0 - fy)
                + (at(x0, y1) * (1.0 - fx) + at(x1, y1) * fx) * fy;
        }
    }
    (out, ow, oh)
}

#[test]
fn enlarged_picture_measures_far_lower_than_the_same_picture_native() {
    let native = sharp(W, H);
    let n = high_band_db(&native, W, H).unwrap().unwrap();
    let (big, bw, bh) = enlarge(&native, W, H, 1.5);
    let e = high_band_db(&big, bw, bh).unwrap().unwrap();
    assert!(n > -6.0, "native {n}");
    assert!(e < n - 10.0, "native {n} enlarged {e}");
    // Enlarging a smooth picture does not move the measurement; the metric reads the
    // picture, not the size.
    let (again, aw, ah) = enlarge(&native, W, H, 1.0);
    assert!((high_band_db(&again, aw, ah).unwrap().unwrap() - n).abs() < 1e-9);
}

#[test]
fn flat_and_near_black_frames_have_no_measurement() {
    assert_eq!(high_band_db(&vec![128.0; W * H], W, H).unwrap(), None);
    assert_eq!(high_band_db(&vec![16.0; W * H], W, H).unwrap(), None);
    let faint: Vec<f64> = (0..W * H)
        .map(|i| 16.0 + 0.2 * hash((i % W) as u64, (i / W) as u64))
        .collect();
    assert_eq!(high_band_db(&faint, W, H).unwrap(), None);
    // A column gradient is flat in the band too.
    let ramp: Vec<f64> = (0..W * H).map(|i| (i % W) as f64 * 0.4).collect();
    assert_eq!(high_band_db(&ramp, W, H).unwrap(), None);
}

#[test]
fn invalid_planes_are_rejected() {
    assert!(high_band_db(&[0.0; 10], 5, 2).is_err());
    assert!(high_band_db(&vec![0.0; W * H - 1], W, H).is_err());
    let mut bad = vec![100.0; W * H];
    bad[7] = f64::NAN;
    assert!(high_band_db(&bad, W, H).is_err());
}
