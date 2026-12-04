//! Light noise reducer for flat areas: non-local means on luma (Buades, Coll and Morel,
//! 2005), own implementation. A 5x5 search window of 3x3 patches, a fixed strength and
//! a hard limit on how far a pixel may move. It reads nothing about the file.
use crate::{Error, Result};

/// Filtering strength in eight-bit codes: a patch whose mean squared difference is
/// `H * H` gets weight 1/e.
const H: f64 = 2.0;
/// Largest change from the input, in eight-bit codes.
const LIMIT: f64 = 2.0;

/// Luma only. Each pixel becomes the weighted mean of the 5x5 window around it, weights
/// `exp(-d2 / H^2)` with `d2` the mean squared difference of the 3x3 patches in
/// eight-bit code units (native codes scale by four at ten bits). Coordinates clamp at
/// the picture border. The result stays within +-2 eight-bit codes of the input and is
/// not rounded: the restore stage carries fractional codes, as the contour pass does.
pub fn denoise(input: &[f64], width: u32, height: u32, depth: u8) -> Result<Vec<f64>> {
    if width == 0
        || height == 0
        || width > 8192
        || height > 8192
        || (width as usize)
            .checked_mul(height as usize)
            .is_none_or(|n| n != input.len() || n > crate::noise::MAX_PIXELS)
    {
        return Err(Error::Limit("restore denoise plane"));
    }
    if !matches!(depth, 8 | 10) {
        return Err(Error::Invalid("restore denoise parameters"));
    }
    let max = f64::from((1_u32 << depth) - 1);
    if input
        .iter()
        .any(|v| !v.is_finite() || !(0.0..=max).contains(v))
    {
        return Err(Error::Invalid("restore code"));
    }
    let scale = f64::from(1_u32 << (depth - 8));
    let (w, h) = (width as i32, height as i32);
    let at = |x: i32, y: i32| {
        input[(y.clamp(0, h - 1) as u32 * width + x.clamp(0, w - 1) as u32) as usize]
    };
    let mut out = input.to_vec();
    for y in 0..h {
        for x in 0..w {
            let centre = at(x, y);
            let mut sum = 0.0;
            let mut weights = 0.0;
            for sy in -2..=2 {
                for sx in -2..=2 {
                    let mut d2 = 0.0;
                    for oy in -1..=1 {
                        for ox in -1..=1 {
                            let d = at(x + ox, y + oy) - at(x + sx + ox, y + sy + oy);
                            d2 += d * d;
                        }
                    }
                    let d2 = d2 / 9.0 / (scale * scale);
                    let weight = (-d2 / (H * H)).exp();
                    sum += weight * at(x + sx, y + sy);
                    weights += weight;
                }
            }
            let limit = LIMIT * scale;
            out[(y as u32 * width + x as u32) as usize] =
                (sum / weights).clamp(centre - limit, centre + limit);
        }
    }
    Ok(out)
}
