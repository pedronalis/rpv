//! Per-block cleanup: [`super::clean`] with the step taken from a map of one quantizer step
//! per codec block, so a block the encoder quantized coarsely is cleaned harder than a fine
//! one. A skipped block already carries its reference's value in the map.
use crate::{Error, Result};

/// `steps` holds one step per block in eight-bit codes, row-major, `map = [columns, rows]`
/// blocks of `block` samples of this plane (16 for luma, 8 for 4:2:0 chroma). The step at a
/// sample is sampled bilinearly between block centres, clamped at the map edge; the map
/// covers the coded picture, so samples are located by position, never by stretching the
/// map over the visible size. `strengths` holds one strength in 0..=1 per block (the player's
/// strength for that block's quantizer) and is sampled the same way. A map with one step and
/// one strength gives exactly `clean` at that step and strength. A sample whose step or
/// strength is zero passes through.
#[allow(clippy::too_many_arguments)]
pub fn clean_qp(
    input: &[f64],
    width: u32,
    height: u32,
    depth: u8,
    steps: &[f64],
    map: [u32; 2],
    block: u32,
    strengths: &[f64],
) -> Result<Vec<f64>> {
    if width == 0
        || height == 0
        || width > 8192
        || height > 8192
        || (width as usize)
            .checked_mul(height as usize)
            .is_none_or(|n| n != input.len() || n > crate::noise::MAX_PIXELS)
    {
        return Err(Error::Limit("restore clean plane"));
    }
    let [columns, rows] = map;
    if block == 0
        || columns == 0
        || rows == 0
        || u64::from(columns) * u64::from(block) < u64::from(width)
        || u64::from(rows) * u64::from(block) < u64::from(height)
        || (columns as usize)
            .checked_mul(rows as usize)
            .is_none_or(|n| n != steps.len() || n != strengths.len())
    {
        return Err(Error::Invalid("restore clean map"));
    }
    if !matches!(depth, 8 | 10)
        || steps
            .iter()
            .any(|s| !s.is_finite() || !(0.0..=65536.0).contains(s))
        || strengths
            .iter()
            .any(|s| !s.is_finite() || !(0.0..=1.0).contains(s))
    {
        return Err(Error::Invalid("restore clean parameters"));
    }
    let max = f64::from((1_u32 << depth) - 1);
    if input
        .iter()
        .any(|v| !v.is_finite() || !(0.0..=max).contains(v))
    {
        return Err(Error::Invalid("restore code"));
    }
    let mut out = input.to_vec();
    if strengths.iter().all(|s| *s == 0.0) {
        return Ok(out);
    }
    // Block-centre coordinates of every column and row, with the two blocks and the weight.
    let axis = |n: u32, blocks: u32| -> Vec<(usize, usize, f64)> {
        (0..n)
            .map(|p| {
                let u = ((f64::from(p) + 0.5) / f64::from(block) - 0.5)
                    .clamp(0.0, f64::from(blocks - 1));
                let i = u.floor() as usize;
                (i, (i + 1).min(blocks as usize - 1), u - i as f64)
            })
            .collect()
    };
    let xs = axis(width, columns);
    let ys = axis(height, rows);
    let at = |x: usize, y: usize| steps[y * columns as usize + x];
    let at_s = |x: usize, y: usize| strengths[y * columns as usize + x];
    for y in 0..height as i32 {
        let (y0, y1, ty) = ys[y as usize];
        for x in 0..width as i32 {
            let (x0, x1, tx) = xs[x as usize];
            let top = at(x0, y0) + tx * (at(x1, y0) - at(x0, y0));
            let bottom = at(x0, y1) + tx * (at(x1, y1) - at(x0, y1));
            let step = top + ty * (bottom - top);
            let top = at_s(x0, y0) + tx * (at_s(x1, y0) - at_s(x0, y0));
            let bottom = at_s(x0, y1) + tx * (at_s(x1, y1) - at_s(x0, y1));
            let strength = top + ty * (bottom - top);
            if step <= 0.0 || strength <= 0.0 {
                continue;
            }
            let sigma = step * 0.25 * f64::from(1_u32 << (depth - 8));
            let limit = sigma * strength;
            let index = (y as u32 * width + x as u32) as usize;
            let center = input[index];
            let mut sum = 0.0;
            let mut weights = 0.0;
            for dy in -1_i32..=1 {
                for dx in -1_i32..=1 {
                    let sx = (x + dx).clamp(0, width as i32 - 1) as u32;
                    let sy = (y + dy).clamp(0, height as i32 - 1) as u32;
                    let neighbor = input[(sy * width + sx) as usize];
                    let distance = (neighbor - center) / sigma;
                    if distance.abs() >= 3.0 {
                        continue;
                    }
                    let spatial = if dx == 0 { 1.0 } else { 0.5 } * if dy == 0 { 1.0 } else { 0.5 };
                    let weight = spatial * (-0.5 * distance * distance).exp();
                    sum += weight * (neighbor - center);
                    weights += weight;
                }
            }
            let delta = (strength * sum / weights).clamp(-limit, limit);
            out[index] = (center + delta).clamp(0.0, max);
        }
    }
    Ok(out)
}
