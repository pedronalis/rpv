//! Stroke-contour cleanup: a clamped smoothing confined to a thin band around strong
//! luma edges, independent of the quantizer. Thresholds are in eight-bit codes and
//! scale by four at ten bits. Parameters follow vs-jetpack `hq_dering` (MIT); the
//! code is original.
use crate::{Error, Result};

/// Squared gradient magnitude above which a pixel is a stroke edge (60 codes).
const EDGE: f64 = 60.0 * 60.0;

/// Luma only. Edge pixels (the stroke itself) and everything beyond one pixel of an
/// edge are returned bit-exact. Inside that band the pixel moves towards the
/// MinBlur of the 3x3 median and mean, limited by an elastic cap of -12/+3 codes
/// (-6/+2 with a measured grain model, which leaves grain alone).
pub fn dering(
    input: &[f64],
    width: u32,
    height: u32,
    depth: u8,
    grain_model: bool,
) -> Result<Vec<f64>> {
    if width == 0
        || height == 0
        || width > 8192
        || height > 8192
        || (width as usize)
            .checked_mul(height as usize)
            .is_none_or(|n| n != input.len() || n > crate::noise::MAX_PIXELS)
    {
        return Err(Error::Limit("restore dering plane"));
    }
    if !matches!(depth, 8 | 10) {
        return Err(Error::Invalid("restore dering parameters"));
    }
    let max = f64::from((1_u32 << depth) - 1);
    if input
        .iter()
        .any(|v| !v.is_finite() || !(0.0..=max).contains(v))
    {
        return Err(Error::Invalid("restore code"));
    }
    let scale = f64::from(1_u32 << (depth - 8));
    let (dark, light) = if grain_model { (6.0, 2.0) } else { (12.0, 3.0) };
    let (w, h) = (width as i32, height as i32);
    let at = |x: i32, y: i32| {
        input[(y.clamp(0, h - 1) as u32 * width + x.clamp(0, w - 1) as u32) as usize]
    };
    let edge = |x: i32, y: i32| {
        let p = |dx: i32, dy: i32| at(x + dx, y + dy);
        let gx = (p(-1, -1) + p(-1, 0) + p(-1, 1)) - (p(1, -1) + p(1, 0) + p(1, 1));
        let gy = (p(-1, -1) + p(0, -1) + p(1, -1)) - (p(-1, 1) + p(0, 1) + p(1, 1));
        gx * gx + gy * gy > EDGE * scale * scale
    };
    let mut out = input.to_vec();
    for y in 0..h {
        for x in 0..w {
            // Only pixels of the plane can be edges; out-of-plane neighbours do not count.
            let near = (-1..=1).any(|dy| {
                (-1..=1).any(|dx| {
                    (0..w).contains(&(x + dx)) && (0..h).contains(&(y + dy)) && edge(x + dx, y + dy)
                })
            });
            if edge(x, y) || !near {
                continue;
            }
            let centre = at(x, y);
            let mut window = [0.0; 9];
            for (i, v) in window.iter_mut().enumerate() {
                *v = at(x + i as i32 % 3 - 1, y + i as i32 / 3 - 1);
            }
            let sum: f64 = window.iter().sum();
            window.sort_by(f64::total_cmp);
            let dm = window[4] - centre;
            let db = (sum - 9.0 * centre) / 9.0;
            let d = if dm * db > 0.0 {
                if dm.abs() < db.abs() { dm } else { db }
            } else {
                0.0
            };
            let t = if d < 0.0 { dark } else { light } * scale;
            let f = ((2.0 * t - d.abs()) / t).clamp(0.0, 1.0);
            out[(y as u32 * width + x as u32) as usize] = (centre + d * f).clamp(0.0, max);
        }
    }
    Ok(out)
}
