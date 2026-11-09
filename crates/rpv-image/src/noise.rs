use crate::{Error, Result};
pub const MAX_PIXELS: usize = 16_777_216;
fn pcg(seed: u32) -> u32 {
    let state = seed.wrapping_mul(747796405).wrapping_add(2891336453);
    let word = ((state >> ((state >> 28) + 4)) ^ state).wrapping_mul(277803737);
    (word >> 22) ^ word
}
/// Rectangular noise, open interval +-0.5 quantization LSB, expectation zero.
/// source_id identifies the source frame; never pass the display refresh count.
/// Invalid depths return zero; quantize() returns a typed error for them.
pub fn dither(x: u32, y: u32, source_id: u64, depth: u8) -> f64 {
    if !(8..=16).contains(&depth) {
        return 0.0;
    }
    let a = pcg(x ^ y.wrapping_mul(0x9e3779b9));
    let b = pcg(a ^ source_id as u32);
    let h = pcg(b ^ ((source_id >> 32) as u32).wrapping_mul(0x85ebca6b));
    ((h as f64 + 0.5) / 4294967296.0 - 0.5) / ((1u32 << depth) - 1) as f64
}
pub fn quantize(value: f64, x: u32, y: u32, source_id: u64, depth: u8) -> Result<u16> {
    if !(8..=16).contains(&depth) || !value.is_finite() {
        return Err(Error::Invalid("quantization"));
    }
    let levels = ((1u32 << depth) - 1) as f64;
    Ok(
        (value.clamp(0.0, 1.0) * levels + dither(x, y, source_id, depth) * levels + 0.5)
            .floor()
            .clamp(0.0, levels) as u16,
    )
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Deband {
    pub enabled: bool,
    pub radius: u8,
    pub threshold: f64,
    pub strength: f64,
}
impl Default for Deband {
    fn default() -> Self {
        Self {
            enabled: false,
            radius: 1,
            threshold: 2.0 / 255.0,
            strength: 0.5,
        }
    }
}
/// Encoded normalized RGB, after output transfer and before dither/quantization.
pub fn deband(
    pixels: &[[f64; 3]],
    width: u32,
    height: u32,
    params: Deband,
) -> Result<Vec<[f64; 3]>> {
    if width == 0
        || height == 0
        || width > 32768
        || height > 32768
        || (width as usize)
            .checked_mul(height as usize)
            .is_none_or(|n| n > MAX_PIXELS || n != pixels.len())
    {
        return Err(Error::Limit("deband dimensions"));
    }
    if !(1..=16).contains(&params.radius)
        || !params.threshold.is_finite()
        || !(0.0..=0.05).contains(&params.threshold)
        || !params.strength.is_finite()
        || !(0.0..=1.0).contains(&params.strength)
        || pixels
            .iter()
            .flatten()
            .any(|v| !v.is_finite() || !(0.0..=1.0).contains(v))
    {
        return Err(Error::Invalid("deband parameters/pixels"));
    }
    let mut out = pixels.to_vec();
    if !params.enabled || params.strength == 0.0 || params.threshold == 0.0 {
        return Ok(out);
    }
    let radius = u32::from(params.radius);
    for y in 0..height {
        for x in 0..width {
            // A truncated cross can turn a texture extremum into a monotone
            // border ramp. Preserve borders instead of inventing neighbors.
            if x < radius
                || y < radius
                || x.saturating_add(radius) >= width
                || y.saturating_add(radius) >= height
            {
                continue;
            }
            let index = |x: u32, y: u32| y as usize * width as usize + x as usize;
            let i = index(x, y);
            let c = pixels[i];
            let l = pixels[index(x.saturating_sub(radius), y)];
            let r = pixels[index(x.saturating_add(radius).min(width - 1), y)];
            let t = pixels[index(x, y.saturating_sub(radius))];
            let b = pixels[index(x, y.saturating_add(radius).min(height - 1))];
            let samples = [c, l, r, t, b];
            let smooth = (0..3).all(|k| {
                let low = samples.iter().map(|p| p[k]).fold(f64::INFINITY, f64::min);
                let high = samples
                    .iter()
                    .map(|p| p[k])
                    .fold(f64::NEG_INFINITY, f64::max);
                // Reject local extrema in either axis: these may be real texture.
                high - low <= params.threshold
                    && c[k] >= l[k].min(r[k])
                    && c[k] <= l[k].max(r[k])
                    && c[k] >= t[k].min(b[k])
                    && c[k] <= t[k].max(b[k])
            });
            if smooth {
                out[i] = std::array::from_fn(|k| {
                    c[k] + params.strength
                        * (samples.iter().map(|p| p[k]).sum::<f64>() / 5.0 - c[k])
                });
            }
        }
    }
    Ok(out)
}
