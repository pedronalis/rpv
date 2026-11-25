//! Grain guard: lets the cleaners act near strokes and keeps the file's own fine texture in
//! flat areas. The change a cleaner proposes is split into a smooth part, always applied, and
//! a fine part, applied only where the local texture rises above the file's own flat-area
//! level (`grain::floor`). Luma only, in native codes.
use crate::{Error, Result};

/// How far above the file's own flat-area texture a neighbourhood must lie before the fine
/// part of the change passes. Measured against the network's gain around strokes.
const K: f64 = 1.5;
/// Gaussian of the smooth part: sigma 1.5, radius 3.
const RADIUS: i32 = 3;
const TWO_SIGMA_SQUARED: f64 = 4.5;

/// `proposed` is the luma of the last earlier stage, `source` the decoded luma. A floor of all
/// zeros returns `proposed` unchanged. The result is not rounded.
pub fn guard(
    source: &[f64],
    proposed: &[f64],
    width: u32,
    height: u32,
    depth: u8,
    floor: &[f64; 8],
) -> Result<Vec<f64>> {
    let n = (width as usize).checked_mul(height as usize);
    if width == 0
        || height == 0
        || width > 8192
        || height > 8192
        || n.is_none_or(|n| {
            n != source.len() || n != proposed.len() || n > crate::noise::MAX_PIXELS
        })
    {
        return Err(Error::Limit("restore guard plane"));
    }
    if !matches!(depth, 8 | 10) || floor.iter().any(|v| !v.is_finite() || *v < 0.0) {
        return Err(Error::Invalid("restore guard parameters"));
    }
    let max = f64::from((1_u32 << depth) - 1);
    if source
        .iter()
        .any(|v| !v.is_finite() || !(0.0..=max).contains(v))
        || proposed.iter().any(|v| !v.is_finite())
    {
        return Err(Error::Invalid("restore code"));
    }
    if floor.iter().all(|v| *v == 0.0) {
        return Ok(proposed.to_vec());
    }
    let scale = f64::from(1_u32 << (depth - 8));
    let (w, h) = (width as i32, height as i32);
    let index =
        |x: i32, y: i32| (y.clamp(0, h - 1) as u32 * width + x.clamp(0, w - 1) as u32) as usize;
    let change: Vec<f64> = proposed.iter().zip(source).map(|(p, s)| p - s).collect();
    let mut kernel = [[0.0; 7]; 7];
    let mut total = 0.0;
    for (j, row) in kernel.iter_mut().enumerate() {
        for (i, v) in row.iter_mut().enumerate() {
            let (dx, dy) = (i as i32 - RADIUS, j as i32 - RADIUS);
            *v = (-f64::from(dx * dx + dy * dy) / TWO_SIGMA_SQUARED).exp();
            total += *v;
        }
    }
    let mut out = vec![0.0; source.len()];
    for y in 0..h {
        for x in 0..w {
            let (mut sum, mut square) = (0.0, 0.0);
            for dy in -2..=2 {
                for dx in -2..=2 {
                    let v = source[index(x + dx, y + dy)];
                    sum += v;
                    square += v * v;
                }
            }
            let mean = sum / 25.0;
            let energy = (square / 25.0 - mean * mean).max(0.0) / (scale * scale);
            let level = K * interpolate(floor, mean / scale);
            let weight = if level == 0.0 {
                1.0
            } else if energy <= level * level {
                0.0
            } else {
                (energy - level * level) / energy
            };
            let mut low = 0.0;
            for (j, row) in kernel.iter().enumerate() {
                for (i, k) in row.iter().enumerate() {
                    low += k * change[index(x + i as i32 - RADIUS, y + j as i32 - RADIUS)];
                }
            }
            low /= total;
            let at = index(x, y);
            out[at] = source[at] + low + weight * (change[at] - low);
        }
    }
    Ok(out)
}

/// Linear in brightness between the bin centres 16, 48, ..., 240, held beyond them.
fn interpolate(floor: &[f64; 8], brightness: f64) -> f64 {
    let at = ((brightness - 16.0) / 32.0).clamp(0.0, 7.0);
    let low = (at.floor() as usize).min(6);
    let t = at - low as f64;
    floor[low] * (1.0 - t) + floor[low + 1] * t
}
